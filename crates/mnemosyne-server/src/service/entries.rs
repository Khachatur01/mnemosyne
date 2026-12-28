//! Direct CRUD, entity resolution, field history, and atomic entity merge
//! over `memory.turso`.

use std::collections::BTreeMap;

use mnemosyne_core::{ClaimAttribution, EntryId, LifecycleStatus};
use mnemosyne_store::{
    EntryUpdate, FieldPatch, NewEntry, ResolveEntityOutcome, embedding_input_for_entry,
};
use serde_json::Value;

use super::{MnemosyneService, OWNER, embed_text_with_router};
use crate::api_types::{
    CreateEntryRequest, DeleteEntryMode, DeleteEntryQuery, DeleteEntryResponse, EntityHistoryQuery,
    EntityHistoryResponse, EntryView, MergeEntitiesRequest, MergeEntitiesResponse, Patch,
    ResolveEntityQuery, UpdateEntryRequest,
};
use crate::error::ServerError;

impl MnemosyneService {
    pub async fn create_entry(
        &self,
        raw_token: Option<&str>,
        request: CreateEntryRequest,
    ) -> Result<EntryView, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        let catalog = self.runtime().catalog.clone();
        self.require_entry_type(fields.entry_type.as_str())?;

        let raw_fields: BTreeMap<String, Value> = fields
            .fields
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect();
        let alias_texts: Vec<String> = fields
            .aliases
            .iter()
            .map(|alias| alias.normalized())
            .collect();
        let embed_input = embedding_input_for_entry(
            fields.title.as_str(),
            &alias_texts,
            &raw_fields,
            &fields.body,
        );
        let is_sensitive = fields.sensitive || fields.entry_type.as_str() == "sensitive";
        let embedding = self
            .embed_text_best_effort(&embed_input, is_sensitive)
            .await;

        let created = self
            .memory
            .create_entry(
                NewEntry {
                    slug: fields.slug,
                    entry_type: fields.entry_type,
                    title: fields.title,
                    status: LifecycleStatus::from(fields.status),
                    sensitive: fields.sensitive,
                    attribution: fields
                        .attribution
                        .unwrap_or(ClaimAttribution::StatedByOwner),
                    author: fields.author,
                    stale_after: fields.stale_after,
                    fields: fields.fields,
                    sources: fields.sources,
                    aliases: fields.aliases,
                    body: fields.body,
                    recorded_at: None,
                    valid_from: fields.valid_from,
                },
                &catalog,
                embedding.as_deref(),
            )
            .await?;

        let detail = self.memory.get_entry_detail(&created.entry_id).await?;
        Ok(EntryView::from_record(
            detail.entry,
            detail.outgoing_links,
            detail.backlinks,
        ))
    }

    pub async fn get_entry(
        &self,
        raw_token: Option<&str>,
        entry_id: &EntryId,
    ) -> Result<EntryView, ServerError> {
        self.authenticate(raw_token)?;
        let detail = self.memory.get_entry_detail(entry_id).await?;
        Ok(EntryView::from_record(
            detail.entry,
            detail.outgoing_links,
            detail.backlinks,
        ))
    }

    pub async fn update_entry(
        &self,
        raw_token: Option<&str>,
        entry_id: &EntryId,
        request: UpdateEntryRequest,
    ) -> Result<EntryView, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        let catalog = self.runtime().catalog.clone();
        if let Some(ref entry_type) = fields.entry_type {
            self.require_entry_type(entry_type.as_str())?;
        }

        // Compute new embedding using projected text before locking MemoryStore.
        let existing = self.memory.get_entry(entry_id).await?;
        let projected_title = fields
            .title
            .as_ref()
            .map(|line| line.as_str().to_owned())
            .unwrap_or(existing.title);
        let projected_aliases = fields
            .aliases
            .as_ref()
            .map(|list| list.iter().map(|alias| alias.normalized()).collect())
            .unwrap_or(existing.aliases);
        let mut projected_fields = existing.fields;
        for (key, value) in &fields.fields {
            match value {
                Some(val) if !val.is_null() => {
                    projected_fields.insert(key.to_string(), val.clone());
                }
                _ => {
                    projected_fields.remove(key.as_str());
                }
            }
        }
        let projected_body = fields.body.clone().unwrap_or(existing.body);
        let embed_input = embedding_input_for_entry(
            &projected_title,
            &projected_aliases,
            &projected_fields,
            &projected_body,
        );
        let projected_sensitive = fields.sensitive.unwrap_or(existing.sensitive);
        let projected_type = fields.entry_type.as_ref().unwrap_or(&existing.entry_type);
        let is_sensitive = projected_sensitive || projected_type.as_str() == "sensitive";
        let embedding = self
            .embed_text_best_effort(&embed_input, is_sensitive)
            .await;

        let update = EntryUpdate {
            slug: fields.slug.map(|patch| match patch {
                Patch::Set(value) => FieldPatch::Set(value),
                Patch::Clear => FieldPatch::Clear,
            }),
            entry_type: fields.entry_type,
            title: fields.title,
            status: fields.status.map(LifecycleStatus::from),
            sensitive: fields.sensitive,
            attribution: fields.attribution,
            author: fields.author.map(|patch| match patch {
                Patch::Set(value) => FieldPatch::Set(value),
                Patch::Clear => FieldPatch::Clear,
            }),
            stale_after: fields.stale_after.map(|patch| match patch {
                Patch::Set(value) => FieldPatch::Set(value),
                Patch::Clear => FieldPatch::Clear,
            }),
            fields: fields.fields,
            sources: fields.sources,
            aliases: fields.aliases,
            body: fields.body,
            recorded_at: None,
            valid_from: fields.valid_from,
        };

        let updated = self
            .memory
            .update_entry(entry_id, update, &catalog, embedding.as_deref())
            .await?;
        let detail = self.memory.get_entry_detail(&updated.entry_id).await?;
        Ok(EntryView::from_record(
            detail.entry,
            detail.outgoing_links,
            detail.backlinks,
        ))
    }

    pub async fn delete_entry(
        &self,
        raw_token: Option<&str>,
        entry_id: &EntryId,
        query: DeleteEntryQuery,
    ) -> Result<DeleteEntryResponse, ServerError> {
        self.authenticate(raw_token)?;
        if query.hard {
            let report = self.memory.hard_forget_entry(entry_id).await?;
            if let Some(store) = &self.notify_store {
                let _ = store.forget_entry(entry_id.as_str()).await;
            }
            Ok(DeleteEntryResponse {
                entry_id: report.entry_id,
                mode: DeleteEntryMode::HardForgotten,
                dangling_links_from: report.dangling_links_from,
            })
        } else {
            let archived = self.memory.archive_entry(entry_id).await?;
            Ok(DeleteEntryResponse {
                entry_id: archived.entry_id,
                mode: DeleteEntryMode::Archived,
                dangling_links_from: Vec::new(),
            })
        }
    }

    pub async fn resolve_entity(
        &self,
        raw_token: Option<&str>,
        query: ResolveEntityQuery,
    ) -> Result<ResolveEntityOutcome, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self
            .memory
            .resolve_entity(query.query.as_str(), query.entry_type.as_ref())
            .await?)
    }

    pub async fn merge_entities(
        &self,
        raw_token: Option<&str>,
        request: MergeEntitiesRequest,
    ) -> Result<MergeEntitiesResponse, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        let catalog = self.runtime().catalog.clone();

        let target = self.memory.get_entry(&fields.target_id).await?;
        let source = self.memory.get_entry(&fields.source_id).await?;
        let projected_body = match fields.merged_body.as_deref() {
            Some(explicit) => explicit.to_owned(),
            None if source.body.trim().is_empty() => target.body.clone(),
            None if target.body.trim().is_empty() => source.body.clone(),
            None => format!("{}\n\n{}", target.body.trim_end(), source.body),
        };
        let embed_input = embedding_input_for_entry(
            &target.title,
            &target.aliases,
            &target.fields,
            &projected_body,
        );
        let is_sensitive = target.sensitive
            || source.sensitive
            || target.entry_type.as_str() == "sensitive"
            || source.entry_type.as_str() == "sensitive";
        let embedding = self
            .embed_text_best_effort(&embed_input, is_sensitive)
            .await;

        let report = self
            .memory
            .merge_entities(
                &fields.source_id,
                &fields.target_id,
                fields.merged_body.as_deref(),
                &catalog,
                embedding.as_deref(),
            )
            .await?;

        let detail = self.memory.get_entry_detail(&report.target_id).await?;
        Ok(MergeEntitiesResponse {
            source_id: report.source_id,
            target_id: report.target_id,
            target: EntryView::from_record(detail.entry, detail.outgoing_links, detail.backlinks),
            merged_aliases: report.merged_aliases,
            updated_entries: report.updated_entries,
            links_rewritten: report.links_rewritten,
            table_rows_rewritten: report.table_rows_rewritten,
        })
    }

    pub async fn entity_history(
        &self,
        raw_token: Option<&str>,
        entry_id: &EntryId,
        query: EntityHistoryQuery,
    ) -> Result<EntityHistoryResponse, ServerError> {
        self.authenticate(raw_token)?;
        let records = self
            .memory
            .entity_history(entry_id, query.field.as_ref(), query.as_of)
            .await?;
        Ok(EntityHistoryResponse {
            entry_id: entry_id.clone(),
            records,
        })
    }

    pub(crate) async fn embed_text_best_effort(
        &self,
        text: &str,
        sensitive: bool,
    ) -> Option<Vec<f32>> {
        let router = self.runtime().router.clone();
        embed_text_with_router(&router, text, sensitive).await
    }
}

pub(crate) fn _owner_actor() -> &'static str {
    OWNER
}
