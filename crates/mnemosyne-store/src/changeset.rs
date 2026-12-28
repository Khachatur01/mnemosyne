use std::collections::{BTreeMap, BTreeSet};

use chrono::{SecondsFormat, Utc};
use mnemosyne_core::{
    ChangeOp, ChangeSet, ChangeSetId, ChangeSetStatus, ClarificationQuestion, ColumnName,
    EntityAlias, EntityTarget, EntryAliasSnapshot, EntryEmbeddingSnapshot, EntryId,
    EntryLinkSnapshot, EntrySnapshot, EntryTermSnapshot, EntryTypeCatalog, FieldHistorySnapshot,
    FieldName, LifecycleStatus, Line, LinkedRowRef, RowId, RowSnapshot, RowTarget, TempRef,
    UndoLog, UndoRecord, normalize_alias,
};
use mnemosyne_notify::{NewTrigger, Trigger, TriggerCondition};
use mnemosyne_okf::{extract_links, rewrite_links};
use mnemosyne_tables::{CellValue, ColumnType, RowStatus, TableRow, TableSchema, TableSlug};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use turso::{Connection, Row, Value};

use crate::error::StoreError;
use crate::memory::{MemoryStore, optional_text, truncate_to_seconds};
use crate::model::{EntryRecord, EntryUpdate, FieldPatch, NewEntry, ResolveEntityOutcome};
use crate::tables::parse_rfc3339_utc;

/// Generates a new canonical `chg_<26-char-ulid>` identifier.
pub fn new_changeset_id() -> Result<ChangeSetId, StoreError> {
    let timestamp_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| StoreError::Random(error.to_string()))?;
    Ok(ChangeSetId::from_parts(timestamp_ms, random))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredChangeSetBody {
    operations: Vec<ChangeOp>,
    clarifications: Vec<ClarificationQuestion>,
}

impl MemoryStore {
    pub async fn insert_changeset(&self, changeset: &ChangeSet) -> Result<ChangeSet, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::insert_changeset_locked(&connection, changeset).await?;
            Self::fetch_changeset_locked(&connection, &changeset.id).await
        })
        .await
    }

    pub async fn get_changeset(&self, id: &ChangeSetId) -> Result<ChangeSet, StoreError> {
        let connection = self.connection.lock().await;
        Self::fetch_changeset_locked(&connection, id).await
    }

    pub async fn list_changesets(
        &self,
        status_filter: Option<ChangeSetStatus>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ChangeSet>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let connection = self.connection.lock().await;
        let mut rows = match status_filter {
            Some(status) => {
                connection
                    .query(
                        "SELECT changeset_id, status, source_kind, source_reference,
                                raw_archive_hash, summary, changeset_json, undo_log_json,
                                created_at, updated_at
                         FROM changesets
                         WHERE status = ?1
                         ORDER BY created_at DESC, changeset_id DESC
                         LIMIT ?2 OFFSET ?3",
                        [
                            Value::Text(status.as_str().to_owned()),
                            Value::Integer(limit as i64),
                            Value::Integer(offset as i64),
                        ],
                    )
                    .await?
            }
            None => {
                connection
                    .query(
                        "SELECT changeset_id, status, source_kind, source_reference,
                                raw_archive_hash, summary, changeset_json, undo_log_json,
                                created_at, updated_at
                         FROM changesets
                         ORDER BY created_at DESC, changeset_id DESC
                         LIMIT ?1 OFFSET ?2",
                        [Value::Integer(limit as i64), Value::Integer(offset as i64)],
                    )
                    .await?
            }
        };

        let mut changesets = Vec::new();
        while let Some(row) = rows.next().await? {
            changesets.push(decode_changeset_row(&row)?);
        }
        Ok(changesets)
    }

    pub async fn update_changeset(&self, changeset: &ChangeSet) -> Result<ChangeSet, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let _ = Self::fetch_changeset_locked(&connection, &changeset.id).await?;
            Self::update_changeset_row_locked(&connection, changeset).await?;
            Self::fetch_changeset_locked(&connection, &changeset.id).await
        })
        .await
    }

    pub async fn reject_changeset(
        &self,
        id: &ChangeSetId,
        reason: Option<&str>,
    ) -> Result<ChangeSet, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut current = Self::fetch_changeset_locked(&connection, id).await?;
            match current.status {
                ChangeSetStatus::NeedsClarification | ChangeSetStatus::PendingReview => {}
                other => {
                    return Err(StoreError::Conflict(format!(
                        "cannot reject changeset `{id}` in `{}` status",
                        other.as_str()
                    )));
                }
            }
            current.status = ChangeSetStatus::Rejected;
            if let Some(reason_text) = reason.map(str::trim).filter(|text| !text.is_empty()) {
                current.summary = format!("{} (rejected: {reason_text})", current.summary);
            }
            current.updated_at = now;
            Self::update_changeset_row_locked(&connection, &current).await?;
            Ok(current)
        })
        .await
    }

    pub async fn commit_changeset(
        &self,
        id: &ChangeSetId,
        edited_operations: Option<Vec<ChangeOp>>,
        catalog: &EntryTypeCatalog,
        embeddings_by_op: &BTreeMap<usize, Vec<f32>>,
    ) -> Result<ChangeSet, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut changeset = Self::fetch_changeset_locked(&connection, id).await?;
            Self::commit_changeset_locked(
                &connection,
                &mut changeset,
                edited_operations,
                catalog,
                embeddings_by_op,
            )
            .await?;
            Ok(changeset)
        })
        .await
    }

    /// Inserts and immediately commits a validated `ChangeSet` in one single
    /// SQLite transaction (used for `auto_apply` captures).
    pub async fn create_and_commit_changeset(
        &self,
        mut changeset: ChangeSet,
        catalog: &EntryTypeCatalog,
        embeddings_by_op: &BTreeMap<usize, Vec<f32>>,
    ) -> Result<ChangeSet, StoreError> {
        changeset.status = ChangeSetStatus::PendingReview;
        changeset.undo_log = None;
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::insert_changeset_locked(&connection, &changeset).await?;
            Self::commit_changeset_locked(
                &connection,
                &mut changeset,
                None,
                catalog,
                embeddings_by_op,
            )
            .await?;
            Ok(changeset)
        })
        .await
    }

    /// Updates a resolved `ChangeSet` and immediately commits it in one single
    /// SQLite transaction (used when `resolve_changeset` satisfies all questions
    /// on an `auto_apply` capture).
    pub async fn update_and_commit_changeset(
        &self,
        mut changeset: ChangeSet,
        catalog: &EntryTypeCatalog,
        embeddings_by_op: &BTreeMap<usize, Vec<f32>>,
    ) -> Result<ChangeSet, StoreError> {
        changeset.status = ChangeSetStatus::PendingReview;
        changeset.undo_log = None;
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let _ = Self::fetch_changeset_locked(&connection, &changeset.id).await?;
            Self::update_changeset_row_locked(&connection, &changeset).await?;
            Self::commit_changeset_locked(
                &connection,
                &mut changeset,
                None,
                catalog,
                embeddings_by_op,
            )
            .await?;
            Ok(changeset)
        })
        .await
    }

    pub async fn revert_changeset(&self, id: &ChangeSetId) -> Result<ChangeSet, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut changeset = Self::fetch_changeset_locked(&connection, id).await?;
            if changeset.status != ChangeSetStatus::Applied {
                return Err(StoreError::Conflict(format!(
                    "cannot revert changeset `{id}`: status is `{}`, expected `applied`",
                    changeset.status.as_str()
                )));
            }
            let Some(ref undo_log) = changeset.undo_log else {
                return Err(StoreError::InvalidInput(format!(
                    "changeset `{id}` has no undo log"
                )));
            };

            let mut created_entries: BTreeSet<EntryId> = BTreeSet::new();
            let mut created_rows: BTreeSet<(TableSlug, RowId)> = BTreeSet::new();
            for record in &undo_log.records {
                match record {
                    UndoRecord::CreatedEntry { after } => {
                        created_entries.insert(after.entry_id.clone());
                    }
                    UndoRecord::InsertedRow { table, after } => {
                        created_rows.insert((table.clone(), after.row_id.clone()));
                    }
                    UndoRecord::UpdatedEntry { .. }
                    | UndoRecord::UpdatedRow { .. }
                    | UndoRecord::CreatedTrigger { .. } => {}
                }
            }

            // Revert in reverse execution order so multiple edits to the same
            // entry/row unwind cleanly while verifying each post-apply snapshot.
            for record in undo_log.records.iter().rev() {
                match record {
                    UndoRecord::CreatedEntry { after } => {
                        let current = Self::fetch_entry_locked(&connection, &after.entry_id)
                            .await
                            .map_err(|err| match err {
                                StoreError::NotFound(_) => StoreError::Conflict(format!(
                                    "entry `{}` was deleted after changeset `{id}` was applied",
                                    after.entry_id
                                )),
                                other => other,
                            })?;
                        if snapshot_from_entry(&current) != *after {
                            return Err(StoreError::Conflict(format!(
                                "entry `{}` was modified after changeset `{id}` was applied",
                                after.entry_id
                            )));
                        }
                        Self::ensure_no_external_entry_refs_locked(
                            &connection,
                            id,
                            &after.entry_id,
                            &created_entries,
                            &created_rows,
                        )
                        .await?;
                        Self::delete_entry_records_locked(&connection, &after.entry_id).await?;
                    }
                    UndoRecord::UpdatedEntry {
                        entry_id,
                        before,
                        before_aliases,
                        before_field_history,
                        before_links,
                        before_terms,
                        before_embedding,
                        after,
                    } => {
                        let current = Self::fetch_entry_locked(&connection, entry_id)
                            .await
                            .map_err(|err| match err {
                                StoreError::NotFound(_) => StoreError::Conflict(format!(
                                    "entry `{entry_id}` was deleted after changeset `{id}` was applied"
                                )),
                                other => other,
                            })?;
                        if snapshot_from_entry(&current) != **after {
                            return Err(StoreError::Conflict(format!(
                                "entry `{entry_id}` was modified after changeset `{id}` was applied"
                            )));
                        }
                        let restored = entry_record_from_snapshot(before);
                        Self::update_entry_row(&connection, &restored).await?;
                        Self::restore_entry_aux_locked(
                            &connection,
                            entry_id,
                            before_aliases,
                            before_field_history,
                            before_links,
                            before_terms,
                            before_embedding.as_ref(),
                        )
                        .await?;
                    }
                    UndoRecord::InsertedRow { table, after } => {
                        let table_rec = Self::fetch_table_locked(&connection, table).await?;
                        let current =
                            Self::fetch_row_locked(&connection, &table_rec.schema, &after.row_id)
                                .await
                                .map_err(|err| match err {
                                    StoreError::NotFound(_) => StoreError::Conflict(format!(
                                        "row `{}` in `{table}` was deleted after changeset `{id}` was applied",
                                        after.row_id
                                    )),
                                    other => other,
                                })?;
                        if !rows_match_snapshot(&table_rec.schema, &current, after)? {
                            return Err(StoreError::Conflict(format!(
                                "row `{}` in `{table}` was modified after changeset `{id}` was applied",
                                after.row_id
                            )));
                        }
                        Self::ensure_no_external_row_refs_locked(
                            &connection,
                            id,
                            &after.row_id,
                            &created_rows,
                        )
                        .await?;
                        connection
                            .execute(
                                "DELETE FROM table_refs WHERE source_table = ?1 AND source_row_id = ?2",
                                [
                                    Value::Text(table.as_str().to_owned()),
                                    Value::Text(after.row_id.as_str().to_owned()),
                                ],
                            )
                            .await?;
                        let delete_sql = format!(
                            "DELETE FROM {} WHERE \"_row_id\" = ?1",
                            table.quoted_sql_table_name()
                        );
                        connection
                            .execute(&delete_sql, [Value::Text(after.row_id.as_str().to_owned())])
                            .await?;
                    }
                    UndoRecord::UpdatedRow {
                        table,
                        row_id,
                        before,
                        after,
                    } => {
                        let table_rec = Self::fetch_table_locked(&connection, table).await?;
                        let current =
                            Self::fetch_row_locked(&connection, &table_rec.schema, row_id)
                                .await
                                .map_err(|err| match err {
                                    StoreError::NotFound(_) => StoreError::Conflict(format!(
                                        "row `{row_id}` in `{table}` was deleted after changeset `{id}` was applied"
                                    )),
                                    other => other,
                                })?;
                        if !rows_match_snapshot(&table_rec.schema, &current, after)? {
                            return Err(StoreError::Conflict(format!(
                                "row `{row_id}` in `{table}` was modified after changeset `{id}` was applied"
                            )));
                        }
                        let restored = row_from_snapshot(&table_rec.schema, before)?;
                        Self::write_row_state_locked(&connection, &table_rec.schema, &restored)
                            .await?;
                    }
                    UndoRecord::CreatedTrigger {
                        trigger_id,
                        after_json,
                    } => {
                        let current = Self::fetch_trigger_locked(&connection, trigger_id)
                            .await
                            .map_err(|err| match err {
                                StoreError::NotFound(_) => StoreError::Conflict(format!(
                                    "trigger `{trigger_id}` was deleted after changeset `{id}` was applied"
                                )),
                                other => other,
                            })?;
                        let expected: Trigger = serde_json::from_value(after_json.clone())?;
                        if current != expected {
                            return Err(StoreError::Conflict(format!(
                                "trigger `{trigger_id}` was modified after changeset `{id}` was applied"
                            )));
                        }
                        connection
                            .execute(
                                "DELETE FROM triggers WHERE trigger_id = ?1",
                                [Value::Text(trigger_id.as_str().to_owned())],
                            )
                            .await?;
                    }
                }
            }

            changeset.status = ChangeSetStatus::Reverted;
            changeset.updated_at = now;
            Self::update_changeset_row_locked(&connection, &changeset).await?;
            Ok(changeset)
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn insert_changeset_locked(
        connection: &Connection,
        changeset: &ChangeSet,
    ) -> Result<(), StoreError> {
        let body_json = serde_json::to_string(&StoredChangeSetBody {
            operations: changeset.operations.clone(),
            clarifications: changeset.clarifications.clone(),
        })?;
        let undo_json = changeset
            .undo_log
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let created_at = changeset
            .created_at
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let updated_at = changeset
            .updated_at
            .to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "INSERT INTO changesets (
                    changeset_id, status, source_kind, source_reference,
                    raw_archive_hash, summary, changeset_json, undo_log_json,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                [
                    Value::Text(changeset.id.as_str().to_owned()),
                    Value::Text(changeset.status.as_str().to_owned()),
                    Value::Text(changeset.source_kind.clone()),
                    Value::Text(changeset.source_reference.clone()),
                    Value::Text(changeset.raw_archive_hash.clone()),
                    Value::Text(changeset.summary.clone()),
                    Value::Text(body_json),
                    optional_text(undo_json.as_deref()),
                    Value::Text(created_at),
                    Value::Text(updated_at),
                ],
            )
            .await?;
        Ok(())
    }

    async fn update_changeset_row_locked(
        connection: &Connection,
        changeset: &ChangeSet,
    ) -> Result<(), StoreError> {
        let body_json = serde_json::to_string(&StoredChangeSetBody {
            operations: changeset.operations.clone(),
            clarifications: changeset.clarifications.clone(),
        })?;
        let undo_json = changeset
            .undo_log
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let updated_at = changeset
            .updated_at
            .to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "UPDATE changesets SET
                    status = ?1,
                    summary = ?2,
                    changeset_json = ?3,
                    undo_log_json = ?4,
                    updated_at = ?5
                 WHERE changeset_id = ?6",
                [
                    Value::Text(changeset.status.as_str().to_owned()),
                    Value::Text(changeset.summary.clone()),
                    Value::Text(body_json),
                    optional_text(undo_json.as_deref()),
                    Value::Text(updated_at),
                    Value::Text(changeset.id.as_str().to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn fetch_changeset_locked(
        connection: &Connection,
        id: &ChangeSetId,
    ) -> Result<ChangeSet, StoreError> {
        let mut rows = connection
            .query(
                "SELECT changeset_id, status, source_kind, source_reference,
                        raw_archive_hash, summary, changeset_json, undo_log_json,
                        created_at, updated_at
                 FROM changesets WHERE changeset_id = ?1",
                [Value::Text(id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!("no changeset `{id}`")));
        };
        decode_changeset_row(&row)
    }

    async fn commit_changeset_locked(
        connection: &Connection,
        changeset: &mut ChangeSet,
        edited_operations: Option<Vec<ChangeOp>>,
        catalog: &EntryTypeCatalog,
        embeddings_by_op: &BTreeMap<usize, Vec<f32>>,
    ) -> Result<(), StoreError> {
        match changeset.status {
            ChangeSetStatus::PendingReview => {}
            ChangeSetStatus::NeedsClarification => {
                return Err(StoreError::Conflict(format!(
                    "changeset `{}` needs clarification before commit",
                    changeset.id
                )));
            }
            other => {
                return Err(StoreError::Conflict(format!(
                    "cannot commit changeset `{}` in `{}` status",
                    changeset.id,
                    other.as_str()
                )));
            }
        }

        if let Some(ops) = edited_operations {
            if ops.is_empty() {
                return Err(StoreError::InvalidInput(
                    "`edited_operations` cannot be empty".to_owned(),
                ));
            }
            changeset.operations = ops;
        }
        if changeset.operations.is_empty() {
            return Err(StoreError::InvalidInput(
                "cannot commit a changeset with zero operations".to_owned(),
            ));
        }

        let mut entity_temp_map: BTreeMap<TempRef, EntryId> = BTreeMap::new();
        let mut row_temp_map: BTreeMap<TempRef, (TableSlug, RowId)> = BTreeMap::new();
        let mut undo_records: Vec<UndoRecord> = Vec::with_capacity(changeset.operations.len());

        for (op_index, op) in changeset.operations.iter().enumerate() {
            let embedding = embeddings_by_op.get(&op_index).map(Vec::as_slice);
            match op {
                ChangeOp::CreateEntity {
                    temp_ref,
                    entry_type,
                    title,
                    slug,
                    body,
                    sensitive,
                    attribution,
                    author,
                    stale_after,
                    fields,
                    aliases,
                    sources,
                    valid_from,
                    quotes: _,
                } => {
                    if let Some(tref) = temp_ref {
                        ensure_unique_temp_ref(tref, &entity_temp_map, &row_temp_map)?;
                    }
                    let resolved_body = rewrite_temp_links(body, &entity_temp_map)?;
                    let resolved_fields = substitute_temp_refs_in_fields(fields, &entity_temp_map)?;
                    let existing_match = if catalog
                        .get(entry_type.as_str())
                        .is_some_and(|def| def.identifiable)
                    {
                        let mut matched = match Self::resolve_entity_locked(
                            connection,
                            title.as_str(),
                            Some(entry_type),
                            &[],
                        )
                        .await?
                        {
                            ResolveEntityOutcome::Exact { entity } => Some(entity),
                            _ => None,
                        };
                        if matched.is_none() {
                            for alias in aliases {
                                if let ResolveEntityOutcome::Exact { entity } =
                                    Self::resolve_entity_locked(
                                        connection,
                                        alias.as_str(),
                                        Some(entry_type),
                                        &[],
                                    )
                                    .await?
                                {
                                    matched = Some(entity);
                                    break;
                                }
                            }
                        }
                        matched
                    } else {
                        None
                    };

                    if let Some(existing) = existing_match {
                        let target_id = existing.entry_id;
                        let before = Self::fetch_entry_locked(connection, &target_id).await?;
                        let (
                            before_aliases,
                            before_field_history,
                            before_links,
                            before_terms,
                            before_embedding,
                        ) = Self::capture_entry_aux_locked(connection, &target_id).await?;

                        let next_body = if resolved_body.trim().is_empty() {
                            None
                        } else if before.body.trim().is_empty() {
                            Some(resolved_body)
                        } else if !before.body.contains(resolved_body.trim()) {
                            Some(format!("{}\n\n{resolved_body}", before.body.trim_end()))
                        } else {
                            None
                        };

                        let fields_patch: BTreeMap<FieldName, Option<JsonValue>> = resolved_fields
                            .into_iter()
                            .map(|(field_name, value)| (field_name, Some(value)))
                            .collect();

                        let mut seen_aliases: BTreeSet<String> = BTreeSet::new();
                        let mut merged_aliases: Vec<EntityAlias> = Vec::new();
                        for raw in &before.aliases {
                            if let Ok(alias) = EntityAlias::new(raw) {
                                let norm = normalize_alias(alias.as_str());
                                if seen_aliases.insert(norm) {
                                    merged_aliases.push(alias);
                                }
                            }
                        }
                        for alias in aliases {
                            let norm = normalize_alias(alias.as_str());
                            if seen_aliases.insert(norm) {
                                merged_aliases.push(alias.clone());
                            }
                        }
                        let norm_title = normalize_alias(title.as_str());
                        if norm_title != normalize_alias(&before.title)
                            && seen_aliases.insert(norm_title)
                            && let Ok(title_alias) = EntityAlias::new(title.as_str())
                        {
                            merged_aliases.push(title_alias);
                        }
                        let next_aliases = (!merged_aliases.is_empty()).then_some(merged_aliases);

                        let mut merged_sources: Vec<Line> = before
                            .sources
                            .iter()
                            .filter_map(|raw| Line::new(raw).ok())
                            .collect();
                        for src in sources {
                            if !merged_sources.contains(src) {
                                merged_sources.push(src.clone());
                            }
                        }
                        let next_sources = (!merged_sources.is_empty()).then_some(merged_sources);

                        let update = EntryUpdate {
                            slug: None,
                            entry_type: None,
                            title: None,
                            status: None,
                            sensitive: (*sensitive && !before.sensitive).then_some(true),
                            attribution: None,
                            author: None,
                            stale_after: stale_after.map(FieldPatch::Set),
                            fields: fields_patch,
                            sources: next_sources,
                            aliases: next_aliases,
                            body: next_body,
                            recorded_at: None,
                            valid_from: *valid_from,
                        };
                        let updated = Self::update_entry_locked(
                            connection, &target_id, update, catalog, embedding,
                        )
                        .await?;
                        if let Some(tref) = temp_ref {
                            entity_temp_map.insert(tref.clone(), target_id.clone());
                        }
                        undo_records.push(UndoRecord::UpdatedEntry {
                            entry_id: target_id,
                            before: Box::new(snapshot_from_entry(&before)),
                            before_aliases,
                            before_field_history,
                            before_links,
                            before_terms,
                            before_embedding,
                            after: Box::new(snapshot_from_entry(&updated)),
                        });
                        continue;
                    }

                    let new_entry = NewEntry {
                        slug: slug.clone(),
                        entry_type: entry_type.clone(),
                        title: title.clone(),
                        status: LifecycleStatus::Active,
                        sensitive: *sensitive,
                        attribution: *attribution,
                        author: author.clone(),
                        stale_after: *stale_after,
                        fields: resolved_fields,
                        sources: sources.clone(),
                        aliases: aliases.clone(),
                        body: resolved_body,
                        recorded_at: None,
                        valid_from: *valid_from,
                    };
                    let created =
                        Self::create_entry_locked(connection, new_entry, catalog, embedding)
                            .await?;
                    if let Some(tref) = temp_ref {
                        entity_temp_map.insert(tref.clone(), created.entry_id.clone());
                    }
                    undo_records.push(UndoRecord::CreatedEntry {
                        after: snapshot_from_entry(&created),
                    });
                }
                ChangeOp::UpdateEntity {
                    target,
                    title,
                    body_append,
                    body_replace,
                    sensitive,
                    stale_after,
                    fields,
                    add_aliases,
                    add_sources,
                    valid_from,
                    quotes: _,
                } => {
                    let target_id = resolve_entity_target(target, &entity_temp_map)?;
                    let before = Self::fetch_entry_locked(connection, &target_id).await?;
                    if before.status == LifecycleStatus::Archived {
                        return Err(StoreError::Conflict(format!(
                            "cannot update archived entry `{target_id}`"
                        )));
                    }
                    let (
                        before_aliases,
                        before_field_history,
                        before_links,
                        before_terms,
                        before_embedding,
                    ) = Self::capture_entry_aux_locked(connection, &target_id).await?;

                    let next_body = if let Some(replaced) = body_replace {
                        Some(rewrite_temp_links(replaced, &entity_temp_map)?)
                    } else if let Some(appended) = body_append {
                        let resolved_append = rewrite_temp_links(appended, &entity_temp_map)?;
                        if before.body.trim().is_empty() {
                            Some(resolved_append)
                        } else {
                            Some(format!("{}\n\n{resolved_append}", before.body.trim_end()))
                        }
                    } else {
                        None
                    };

                    let mut resolved_fields = BTreeMap::new();
                    for (field_name, maybe_val) in fields {
                        let next_val = match maybe_val {
                            Some(val) => Some(substitute_temp_refs_in_json(val, &entity_temp_map)?),
                            None => None,
                        };
                        resolved_fields.insert(field_name.clone(), next_val);
                    }

                    let next_aliases = if add_aliases.is_empty() {
                        None
                    } else {
                        let mut merged: Vec<mnemosyne_core::EntityAlias> = before
                            .aliases
                            .iter()
                            .filter_map(|raw| mnemosyne_core::EntityAlias::new(raw).ok())
                            .collect();
                        merged.extend(add_aliases.iter().cloned());
                        Some(merged)
                    };

                    let next_sources = if add_sources.is_empty() {
                        None
                    } else {
                        let mut merged: Vec<Line> = before
                            .sources
                            .iter()
                            .filter_map(|raw| Line::new(raw).ok())
                            .collect();
                        for src in add_sources {
                            if !merged.contains(src) {
                                merged.push(src.clone());
                            }
                        }
                        Some(merged)
                    };

                    let update = EntryUpdate {
                        slug: None,
                        entry_type: None,
                        title: title.clone(),
                        status: None,
                        sensitive: *sensitive,
                        attribution: None,
                        author: None,
                        stale_after: stale_after.map(FieldPatch::Set),
                        fields: resolved_fields,
                        sources: next_sources,
                        aliases: next_aliases,
                        body: next_body,
                        recorded_at: None,
                        valid_from: *valid_from,
                    };

                    let updated = Self::update_entry_locked(
                        connection, &target_id, update, catalog, embedding,
                    )
                    .await?;

                    undo_records.push(UndoRecord::UpdatedEntry {
                        entry_id: target_id,
                        before: Box::new(snapshot_from_entry(&before)),
                        before_aliases,
                        before_field_history,
                        before_links,
                        before_terms,
                        before_embedding,
                        after: Box::new(snapshot_from_entry(&updated)),
                    });
                }
                ChangeOp::CreateNote {
                    temp_ref,
                    entry_type,
                    title,
                    slug,
                    body,
                    sensitive,
                    attribution,
                    author,
                    stale_after,
                    fields,
                    links,
                    sources,
                    quotes: _,
                } => {
                    if let Some(tref) = temp_ref {
                        ensure_unique_temp_ref(tref, &entity_temp_map, &row_temp_map)?;
                    }
                    let mut resolved_links: Vec<EntryId> = Vec::with_capacity(links.len());
                    for link_target in links {
                        let target_id = resolve_entity_target(link_target, &entity_temp_map)?;
                        let target_entry = Self::fetch_entry_locked(connection, &target_id).await?;
                        if target_entry.status == LifecycleStatus::Archived {
                            return Err(StoreError::InvalidInput(format!(
                                "note cannot link to archived entry `{target_id}`"
                            )));
                        }
                        if !resolved_links.contains(&target_id) {
                            resolved_links.push(target_id);
                        }
                    }

                    let resolved_body = rewrite_temp_links(body, &entity_temp_map)?;
                    let resolved_fields = substitute_temp_refs_in_fields(fields, &entity_temp_map)?;

                    let new_entry = NewEntry {
                        slug: slug.clone(),
                        entry_type: entry_type.clone(),
                        title: title.clone(),
                        status: LifecycleStatus::Active,
                        sensitive: *sensitive,
                        attribution: *attribution,
                        author: author.clone(),
                        stale_after: *stale_after,
                        fields: resolved_fields,
                        sources: sources.clone(),
                        aliases: Vec::new(),
                        body: resolved_body,
                        recorded_at: None,
                        valid_from: None,
                    };
                    let created =
                        Self::create_entry_locked(connection, new_entry, catalog, embedding)
                            .await?;

                    // Record explicit entity links not already represented as wikilinks in body.
                    let existing_wiki_targets: BTreeSet<String> =
                        extract_links(&created.body).into_iter().collect();
                    let mut position = existing_wiki_targets.len() as i64;
                    for target_id in resolved_links {
                        if !existing_wiki_targets.contains(target_id.as_str()) {
                            connection
                                .execute(
                                    "INSERT OR IGNORE INTO entry_links (source_id, target_id, label, link_kind, position)
                                     VALUES (?1, ?2, NULL, 'field_ref', ?3)",
                                    [
                                        Value::Text(created.entry_id.as_str().to_owned()),
                                        Value::Text(target_id.as_str().to_owned()),
                                        Value::Integer(position),
                                    ],
                                )
                                .await?;
                            position += 1;
                        }
                    }

                    if let Some(tref) = temp_ref {
                        entity_temp_map.insert(tref.clone(), created.entry_id.clone());
                    }
                    undo_records.push(UndoRecord::CreatedEntry {
                        after: snapshot_from_entry(&created),
                    });
                }
                ChangeOp::InsertRow {
                    temp_ref,
                    table,
                    cells,
                    source,
                    quotes: _,
                } => {
                    if let Some(tref) = temp_ref {
                        ensure_unique_temp_ref(tref, &entity_temp_map, &row_temp_map)?;
                    }
                    let table_rec = Self::fetch_table_locked(connection, table).await?;
                    let resolved_cells = resolve_cells_temp_refs(
                        &table_rec.schema,
                        cells,
                        &entity_temp_map,
                        &row_temp_map,
                    )?;
                    let inserted = Self::insert_row_locked(
                        connection,
                        table,
                        resolved_cells,
                        source.as_ref().map(|line| line.as_str()),
                    )
                    .await?;
                    if let Some(tref) = temp_ref {
                        row_temp_map.insert(tref.clone(), (table.clone(), inserted.row_id.clone()));
                    }
                    undo_records.push(UndoRecord::InsertedRow {
                        table: table.clone(),
                        after: snapshot_from_row(&inserted),
                    });
                }
                ChangeOp::UpdateRow {
                    table,
                    row_id,
                    cells,
                    source,
                    quotes: _,
                } => {
                    let table_rec = Self::fetch_table_locked(connection, table).await?;
                    let resolved_row_id = match row_id {
                        RowTarget::Row(id) => id.clone(),
                        RowTarget::Temp(tref) => {
                            let (target_table, id) = row_temp_map.get(tref).ok_or_else(|| {
                                StoreError::InvalidInput(format!(
                                    "unresolved row temp_ref `{tref}`"
                                ))
                            })?;
                            if target_table != table {
                                return Err(StoreError::InvalidInput(format!(
                                    "temp_ref `{tref}` belongs to table `{target_table}`, not `{table}`"
                                )));
                            }
                            id.clone()
                        }
                    };
                    let before =
                        Self::fetch_row_locked(connection, &table_rec.schema, &resolved_row_id)
                            .await?;
                    let mut patch: BTreeMap<ColumnName, Option<JsonValue>> = BTreeMap::new();
                    for (col_name, maybe_val) in cells {
                        let next_val = match maybe_val {
                            Some(val) => Some(resolve_single_cell_temp_ref(
                                &table_rec.schema,
                                col_name,
                                val,
                                &entity_temp_map,
                                &row_temp_map,
                            )?),
                            None => None,
                        };
                        patch.insert(col_name.clone(), next_val);
                    }
                    let source_patch = source
                        .as_ref()
                        .map(|inner| inner.as_ref().map(|line| line.as_str()));
                    let updated = Self::update_row_locked(
                        connection,
                        table,
                        &resolved_row_id,
                        patch,
                        source_patch,
                    )
                    .await?;
                    undo_records.push(UndoRecord::UpdatedRow {
                        table: table.clone(),
                        row_id: resolved_row_id,
                        before: snapshot_from_row(&before),
                        after: snapshot_from_row(&updated),
                    });
                }
                ChangeOp::CreateTrigger {
                    title,
                    body,
                    condition,
                    delivery_mode,
                    linked_entities,
                    linked_row,
                    context_entity,
                    quotes: _,
                } => {
                    let mut resolved_linked_entities = Vec::with_capacity(linked_entities.len());
                    for target in linked_entities {
                        let eid = resolve_entity_target(target, &entity_temp_map)?;
                        if !resolved_linked_entities.contains(&eid) {
                            resolved_linked_entities.push(eid);
                        }
                    }
                    let resolved_context = context_entity
                        .as_ref()
                        .map(|target| resolve_entity_target(target, &entity_temp_map))
                        .transpose()?;
                    let resolved_linked_row = match linked_row {
                        Some(lr) => {
                            let row_id = resolve_row_target(&lr.table, &lr.row_id, &row_temp_map)?;
                            Some(LinkedRowRef {
                                table: lr.table.clone(),
                                row_id,
                            })
                        }
                        None => None,
                    };

                    let resolved_cond_json = resolve_trigger_condition_temp_refs(
                        condition,
                        &entity_temp_map,
                        &row_temp_map,
                    )?;
                    let parsed_condition: TriggerCondition =
                        serde_json::from_value(resolved_cond_json).map_err(|error| {
                            StoreError::InvalidInput(format!("invalid trigger condition: {error}"))
                        })?;

                    let now_trigger = truncate_to_seconds(Utc::now());
                    let new_trigger = NewTrigger {
                        title: title.to_string(),
                        body: body.clone(),
                        condition: parsed_condition,
                        delivery_mode: *delivery_mode,
                        linked_entities: resolved_linked_entities,
                        linked_row: resolved_linked_row,
                        context_entity_id: resolved_context,
                        channels: BTreeSet::new(),
                    };
                    let created =
                        Self::create_trigger_locked(connection, new_trigger, now_trigger).await?;
                    let after_json = serde_json::to_value(&created)?;
                    undo_records.push(UndoRecord::CreatedTrigger {
                        trigger_id: created.trigger_id,
                        after_json,
                    });
                }
            }
        }

        let now = truncate_to_seconds(Utc::now());
        changeset.status = ChangeSetStatus::Applied;
        changeset.undo_log = Some(UndoLog {
            applied_at: now,
            records: undo_records,
        });
        changeset.updated_at = now;
        Self::update_changeset_row_locked(connection, changeset).await?;
        Ok(())
    }

    async fn capture_entry_aux_locked(
        connection: &Connection,
        entry_id: &EntryId,
    ) -> Result<
        (
            Vec<EntryAliasSnapshot>,
            Vec<FieldHistorySnapshot>,
            Vec<EntryLinkSnapshot>,
            Vec<EntryTermSnapshot>,
            Option<EntryEmbeddingSnapshot>,
        ),
        StoreError,
    > {
        let id_text = entry_id.as_str().to_owned();

        let mut aliases = Vec::new();
        let mut alias_rows = connection
            .query(
                "SELECT alias_normalized, alias_kind FROM entity_aliases
                 WHERE entry_id = ?1 ORDER BY alias_normalized ASC, alias_kind ASC",
                [Value::Text(id_text.clone())],
            )
            .await?;
        while let Some(row) = alias_rows.next().await? {
            aliases.push(EntryAliasSnapshot {
                alias_normalized: row.get(0)?,
                alias_kind: row.get(1)?,
            });
        }
        drop(alias_rows);

        let mut history = Vec::new();
        let mut history_rows = connection
            .query(
                "SELECT history_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                 FROM entity_field_history
                 WHERE entry_id = ?1 ORDER BY history_id ASC",
                [Value::Text(id_text.clone())],
            )
            .await?;
        while let Some(row) = history_rows.next().await? {
            history.push(FieldHistorySnapshot {
                history_id: row.get(0)?,
                field_name: row.get(1)?,
                value_json: row.get(2)?,
                valid_from: row.get(3)?,
                valid_to: row.get(4)?,
                source: row.get(5)?,
                recorded_at: row.get(6)?,
            });
        }
        drop(history_rows);

        let mut links = Vec::new();
        let mut link_rows = connection
            .query(
                "SELECT target_id, label, link_kind, position
                 FROM entry_links
                 WHERE source_id = ?1 ORDER BY position ASC, link_kind ASC, target_id ASC",
                [Value::Text(id_text.clone())],
            )
            .await?;
        while let Some(row) = link_rows.next().await? {
            links.push(EntryLinkSnapshot {
                target_id: row.get(0)?,
                label: row.get(1)?,
                link_kind: row.get(2)?,
                position: row.get(3)?,
            });
        }
        drop(link_rows);

        let mut terms = Vec::new();
        let mut term_rows = connection
            .query(
                "SELECT term, weighted_frequency FROM entry_terms
                 WHERE entry_id = ?1 ORDER BY term ASC",
                [Value::Text(id_text.clone())],
            )
            .await?;
        while let Some(row) = term_rows.next().await? {
            terms.push(EntryTermSnapshot {
                term: row.get(0)?,
                weighted_frequency: row.get(1)?,
            });
        }
        drop(term_rows);

        let mut emb_rows = connection
            .query(
                "SELECT dimensions, vector_le FROM entry_embeddings WHERE entry_id = ?1",
                [Value::Text(id_text)],
            )
            .await?;
        let embedding = match emb_rows.next().await? {
            Some(row) => Some(EntryEmbeddingSnapshot {
                dimensions: row.get(0)?,
                vector_le: row.get(1)?,
            }),
            None => None,
        };

        Ok((aliases, history, links, terms, embedding))
    }

    async fn restore_entry_aux_locked(
        connection: &Connection,
        entry_id: &EntryId,
        aliases: &[EntryAliasSnapshot],
        field_history: &[FieldHistorySnapshot],
        links: &[EntryLinkSnapshot],
        terms: &[EntryTermSnapshot],
        embedding: Option<&EntryEmbeddingSnapshot>,
    ) -> Result<(), StoreError> {
        let id_param = || [Value::Text(entry_id.as_str().to_owned())];
        for sql in [
            "DELETE FROM entity_aliases WHERE entry_id = ?1",
            "DELETE FROM entity_field_history WHERE entry_id = ?1",
            "DELETE FROM entry_links WHERE source_id = ?1",
            "DELETE FROM entry_terms WHERE entry_id = ?1",
            "DELETE FROM entry_embeddings WHERE entry_id = ?1",
        ] {
            connection.execute(sql, id_param()).await?;
        }

        for alias in aliases {
            connection
                .execute(
                    "INSERT INTO entity_aliases (entry_id, alias_normalized, alias_kind)
                     VALUES (?1, ?2, ?3)",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Text(alias.alias_normalized.clone()),
                        Value::Text(alias.alias_kind.clone()),
                    ],
                )
                .await?;
        }

        for row in field_history {
            connection
                .execute(
                    "INSERT INTO entity_field_history (
                        history_id, entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    [
                        Value::Integer(row.history_id),
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Text(row.field_name.clone()),
                        Value::Text(row.value_json.clone()),
                        optional_text(row.valid_from.as_deref()),
                        optional_text(row.valid_to.as_deref()),
                        optional_text(row.source.as_deref()),
                        Value::Text(row.recorded_at.clone()),
                    ],
                )
                .await?;
        }

        for link in links {
            connection
                .execute(
                    "INSERT INTO entry_links (source_id, target_id, label, link_kind, position)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Text(link.target_id.clone()),
                        optional_text(link.label.as_deref()),
                        Value::Text(link.link_kind.clone()),
                        Value::Integer(link.position),
                    ],
                )
                .await?;
        }

        for term in terms {
            connection
                .execute(
                    "INSERT INTO entry_terms (term, entry_id, weighted_frequency)
                     VALUES (?1, ?2, ?3)",
                    [
                        Value::Text(term.term.clone()),
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Real(term.weighted_frequency),
                    ],
                )
                .await?;
        }

        if let Some(emb) = embedding {
            connection
                .execute(
                    "INSERT INTO entry_embeddings (entry_id, dimensions, vector_le)
                     VALUES (?1, ?2, ?3)",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Integer(emb.dimensions),
                        Value::Blob(emb.vector_le.clone()),
                    ],
                )
                .await?;
        }

        Ok(())
    }

    async fn delete_entry_records_locked(
        connection: &Connection,
        entry_id: &EntryId,
    ) -> Result<(), StoreError> {
        let id_param = || [Value::Text(entry_id.as_str().to_owned())];
        for sql in [
            "DELETE FROM entity_aliases WHERE entry_id = ?1",
            "DELETE FROM entity_field_history WHERE entry_id = ?1",
            "DELETE FROM entry_links WHERE source_id = ?1",
            "DELETE FROM entry_terms WHERE entry_id = ?1",
            "DELETE FROM entry_embeddings WHERE entry_id = ?1",
            "DELETE FROM entries WHERE entry_id = ?1",
        ] {
            connection.execute(sql, id_param()).await?;
        }
        Ok(())
    }

    async fn ensure_no_external_entry_refs_locked(
        connection: &Connection,
        changeset_id: &ChangeSetId,
        entry_id: &EntryId,
        created_entries: &BTreeSet<EntryId>,
        created_rows: &BTreeSet<(TableSlug, RowId)>,
    ) -> Result<(), StoreError> {
        let mut link_rows = connection
            .query(
                "SELECT source_id FROM entry_links WHERE target_id = ?1 AND source_id != ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = link_rows.next().await? {
            let source_id = EntryId::new(&row.get::<String>(0)?)?;
            if !created_entries.contains(&source_id) {
                return Err(StoreError::Conflict(format!(
                    "cannot revert changeset `{changeset_id}`: entry `{entry_id}` is now linked from `{source_id}`"
                )));
            }
        }
        drop(link_rows);

        let mut table_ref_rows = connection
            .query(
                "SELECT source_table, source_row_id
                 FROM table_refs
                 WHERE target_kind = 'entity' AND target_id = ?1 AND source_status = 'active'",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = table_ref_rows.next().await? {
            let source_table = TableSlug::new(&row.get::<String>(0)?)?;
            let source_row_id = RowId::new(&row.get::<String>(1)?)?;
            if !created_rows.contains(&(source_table.clone(), source_row_id.clone())) {
                return Err(StoreError::Conflict(format!(
                    "cannot revert changeset `{changeset_id}`: entry `{entry_id}` is referenced by `{source_table}` row `{source_row_id}`"
                )));
            }
        }
        Ok(())
    }

    async fn ensure_no_external_row_refs_locked(
        connection: &Connection,
        changeset_id: &ChangeSetId,
        row_id: &RowId,
        created_rows: &BTreeSet<(TableSlug, RowId)>,
    ) -> Result<(), StoreError> {
        let mut table_ref_rows = connection
            .query(
                "SELECT source_table, source_row_id
                 FROM table_refs
                 WHERE target_kind = 'row' AND target_id = ?1 AND source_status = 'active'",
                [Value::Text(row_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = table_ref_rows.next().await? {
            let source_table = TableSlug::new(&row.get::<String>(0)?)?;
            let source_row_id = RowId::new(&row.get::<String>(1)?)?;
            if !created_rows.contains(&(source_table.clone(), source_row_id.clone())) {
                return Err(StoreError::Conflict(format!(
                    "cannot revert changeset `{changeset_id}`: row `{row_id}` is referenced by `{source_table}` row `{source_row_id}`"
                )));
            }
        }
        Ok(())
    }
}

fn ensure_unique_temp_ref(
    temp_ref: &TempRef,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<(), StoreError> {
    if entity_temp_map.contains_key(temp_ref) || row_temp_map.contains_key(temp_ref) {
        return Err(StoreError::InvalidInput(format!(
            "duplicate temp_ref `{temp_ref}` in changeset"
        )));
    }
    Ok(())
}

fn resolve_entity_target(
    target: &EntityTarget,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
) -> Result<EntryId, StoreError> {
    match target {
        EntityTarget::Entry(id) => Ok(id.clone()),
        EntityTarget::Temp(temp_ref) => entity_temp_map.get(temp_ref).cloned().ok_or_else(|| {
            StoreError::InvalidInput(format!("unresolved entity temp_ref `{temp_ref}`"))
        }),
        EntityTarget::Unresolved(mention) => Err(StoreError::InvalidInput(format!(
            "unresolved entity mention `{mention}`"
        ))),
    }
}

fn resolve_row_target(
    expected_table: &TableSlug,
    target: &RowTarget,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<RowId, StoreError> {
    match target {
        RowTarget::Row(id) => Ok(id.clone()),
        RowTarget::Temp(tref) => {
            let (actual_table, id) = row_temp_map.get(tref).ok_or_else(|| {
                StoreError::InvalidInput(format!("unresolved row temp_ref `{tref}`"))
            })?;
            if actual_table != expected_table {
                return Err(StoreError::InvalidInput(format!(
                    "temp_ref `{tref}` belongs to table `{actual_table}`, not `{expected_table}`"
                )));
            }
            Ok(id.clone())
        }
    }
}

fn resolve_trigger_condition_temp_refs(
    condition: &JsonValue,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<JsonValue, StoreError> {
    let mut out = condition.clone();
    let Some(obj) = out.as_object_mut() else {
        return Ok(out);
    };
    let kind = obj.get("kind").and_then(JsonValue::as_str).unwrap_or("");
    match kind {
        "data_date_relative" => {
            let table_slug = obj
                .get("table")
                .and_then(JsonValue::as_str)
                .map(TableSlug::new)
                .transpose()?;
            if let Some(raw_row_id) = obj.get("row_id").and_then(JsonValue::as_str)
                && raw_row_id.trim().starts_with('$')
            {
                let tref = TempRef::new(raw_row_id.trim())?;
                let (actual_table, resolved_row_id) = row_temp_map.get(&tref).ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        "data_date_relative.row_id references unresolved temp_ref `{tref}`"
                    ))
                })?;
                if let Some(expected_table) = table_slug
                    && actual_table != &expected_table
                {
                    return Err(StoreError::InvalidInput(format!(
                        "temp_ref `{tref}` belongs to table `{actual_table}`, not `{expected_table}`"
                    )));
                }
                obj.insert(
                    "row_id".to_owned(),
                    JsonValue::String(resolved_row_id.as_str().to_owned()),
                );
            }
        }
        "context" | "drift" => {
            if let Some(raw_eid) = obj.get("entity_id").and_then(JsonValue::as_str)
                && raw_eid.trim().starts_with('$')
            {
                let tref = TempRef::new(raw_eid.trim())?;
                let entry_id = entity_temp_map.get(&tref).ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        "{kind}.entity_id references unresolved temp_ref `{tref}`"
                    ))
                })?;
                obj.insert(
                    "entity_id".to_owned(),
                    JsonValue::String(entry_id.as_str().to_owned()),
                );
            }
        }
        "data_threshold" => {
            if let Some(query_val) = obj.get_mut("query") {
                substitute_all_temp_refs_in_json(query_val, entity_temp_map, row_temp_map)?;
            }
        }
        _ => {}
    }
    Ok(out)
}

fn substitute_all_temp_refs_in_json(
    value: &mut JsonValue,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<(), StoreError> {
    match value {
        JsonValue::String(text) if text.trim().starts_with('$') => {
            let tref = TempRef::new(text.trim())?;
            if let Some(entry_id) = entity_temp_map.get(&tref) {
                *text = entry_id.as_str().to_owned();
            } else if let Some((_, row_id)) = row_temp_map.get(&tref) {
                *text = row_id.as_str().to_owned();
            } else {
                return Err(StoreError::InvalidInput(format!(
                    "unresolved temp_ref `{tref}`"
                )));
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                substitute_all_temp_refs_in_json(item, entity_temp_map, row_temp_map)?;
            }
        }
        JsonValue::Object(map) => {
            for val in map.values_mut() {
                substitute_all_temp_refs_in_json(val, entity_temp_map, row_temp_map)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn rewrite_temp_links(
    body: &str,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
) -> Result<String, StoreError> {
    if entity_temp_map.is_empty() {
        return Ok(body.to_owned());
    }
    let mut unresolved: Option<String> = None;
    let rewritten = rewrite_links(body, |target| {
        if let Ok(temp_ref) = TempRef::new(target) {
            if let Some(entry_id) = entity_temp_map.get(&temp_ref) {
                return Some(entry_id.as_str().to_owned());
            }
            unresolved = Some(temp_ref.to_string());
        }
        None
    });
    if let Some(bad) = unresolved {
        return Err(StoreError::InvalidInput(format!(
            "unresolved entity temp_ref `{bad}` in body wikilink"
        )));
    }
    Ok(rewritten)
}

fn substitute_temp_refs_in_fields(
    fields: &BTreeMap<FieldName, JsonValue>,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
) -> Result<BTreeMap<FieldName, JsonValue>, StoreError> {
    let mut out = BTreeMap::new();
    for (key, val) in fields {
        out.insert(
            key.clone(),
            substitute_temp_refs_in_json(val, entity_temp_map)?,
        );
    }
    Ok(out)
}

fn substitute_temp_refs_in_json(
    value: &JsonValue,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
) -> Result<JsonValue, StoreError> {
    match value {
        JsonValue::String(text) if text.trim().starts_with('$') => {
            let temp_ref = TempRef::new(text.trim())?;
            let resolved = entity_temp_map.get(&temp_ref).ok_or_else(|| {
                StoreError::InvalidInput(format!("unresolved entity temp_ref `{temp_ref}`"))
            })?;
            Ok(JsonValue::String(resolved.as_str().to_owned()))
        }
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(substitute_temp_refs_in_json(item, entity_temp_map)?);
            }
            Ok(JsonValue::Array(out))
        }
        _ => Ok(value.clone()),
    }
}

fn resolve_cells_temp_refs(
    schema: &TableSchema,
    cells: &BTreeMap<ColumnName, JsonValue>,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<BTreeMap<ColumnName, JsonValue>, StoreError> {
    let mut out = BTreeMap::new();
    for (col_name, value) in cells {
        out.insert(
            col_name.clone(),
            resolve_single_cell_temp_ref(schema, col_name, value, entity_temp_map, row_temp_map)?,
        );
    }
    Ok(out)
}

fn resolve_single_cell_temp_ref(
    schema: &TableSchema,
    col_name: &ColumnName,
    value: &JsonValue,
    entity_temp_map: &BTreeMap<TempRef, EntryId>,
    row_temp_map: &BTreeMap<TempRef, (TableSlug, RowId)>,
) -> Result<JsonValue, StoreError> {
    let Some(col_def) = schema.column(col_name) else {
        return Ok(value.clone());
    };
    match (&col_def.column_type, value) {
        (ColumnType::EntityRef { .. }, JsonValue::String(text)) if text.trim().starts_with('$') => {
            let temp_ref = TempRef::new(text.trim())?;
            let entry_id = entity_temp_map.get(&temp_ref).ok_or_else(|| {
                StoreError::InvalidInput(format!(
                    "column `{col_name}` references unresolved entity temp_ref `{temp_ref}`"
                ))
            })?;
            Ok(JsonValue::String(entry_id.as_str().to_owned()))
        }
        (ColumnType::MultiEntityRef { .. }, JsonValue::Array(items)) => {
            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                if let Some(text) = item.as_str()
                    && text.trim().starts_with('$')
                {
                    let temp_ref = TempRef::new(text.trim())?;
                    let entry_id = entity_temp_map.get(&temp_ref).ok_or_else(|| {
                        StoreError::InvalidInput(format!(
                            "column `{col_name}` references unresolved entity temp_ref `{temp_ref}`"
                        ))
                    })?;
                    resolved.push(JsonValue::String(entry_id.as_str().to_owned()));
                } else {
                    resolved.push(item.clone());
                }
            }
            Ok(JsonValue::Array(resolved))
        }
        (ColumnType::RowRef { target_table }, JsonValue::String(text))
            if text.trim().starts_with('$') =>
        {
            let temp_ref = TempRef::new(text.trim())?;
            let (actual_table, row_id) = row_temp_map.get(&temp_ref).ok_or_else(|| {
                StoreError::InvalidInput(format!(
                    "column `{col_name}` references unresolved row temp_ref `{temp_ref}`"
                ))
            })?;
            if actual_table != target_table {
                return Err(StoreError::InvalidInput(format!(
                    "column `{col_name}` expects row in `{target_table}`, got `{actual_table}`"
                )));
            }
            Ok(JsonValue::String(row_id.as_str().to_owned()))
        }
        _ => Ok(value.clone()),
    }
}

fn decode_changeset_row(row: &Row) -> Result<ChangeSet, StoreError> {
    let id = ChangeSetId::new(&row.get::<String>(0)?)?;
    let status: ChangeSetStatus = row
        .get::<String>(1)?
        .parse()
        .map_err(StoreError::InvalidInput)?;
    let source_kind: String = row.get(2)?;
    let source_reference: String = row.get(3)?;
    let raw_archive_hash: String = row.get(4)?;
    let summary: String = row.get(5)?;
    let body: StoredChangeSetBody = serde_json::from_str(&row.get::<String>(6)?)?;
    let undo_log: Option<UndoLog> = row
        .get::<Option<String>>(7)?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()?;
    let created_at = parse_rfc3339_utc(&row.get::<String>(8)?, "created_at")?;
    let updated_at = parse_rfc3339_utc(&row.get::<String>(9)?, "updated_at")?;

    Ok(ChangeSet {
        id,
        status,
        source_kind,
        source_reference,
        raw_archive_hash,
        summary,
        operations: body.operations,
        clarifications: body.clarifications,
        undo_log,
        created_at,
        updated_at,
    })
}

fn snapshot_from_entry(entry: &EntryRecord) -> EntrySnapshot {
    EntrySnapshot {
        entry_id: entry.entry_id.clone(),
        slug: entry.slug.clone(),
        entry_type: entry.entry_type.clone(),
        is_entity: entry.is_entity,
        title: entry.title.clone(),
        status: entry.status,
        sensitive: entry.sensitive,
        attribution: entry.attribution,
        author: entry.author.clone(),
        stale_after: entry.stale_after,
        fields: entry.fields.clone(),
        sources: entry.sources.clone(),
        aliases: entry.aliases.clone(),
        body: entry.body.clone(),
        token_count: entry.token_count,
        merged_into: entry.merged_into.clone(),
        created_at: entry.created_at,
        updated_at: entry.updated_at,
    }
}

fn entry_record_from_snapshot(snap: &EntrySnapshot) -> EntryRecord {
    EntryRecord {
        entry_id: snap.entry_id.clone(),
        slug: snap.slug.clone(),
        entry_type: snap.entry_type.clone(),
        is_entity: snap.is_entity,
        title: snap.title.clone(),
        status: snap.status,
        sensitive: snap.sensitive,
        attribution: snap.attribution,
        author: snap.author.clone(),
        stale_after: snap.stale_after,
        fields: snap.fields.clone(),
        sources: snap.sources.clone(),
        aliases: snap.aliases.clone(),
        body: snap.body.clone(),
        token_count: snap.token_count,
        merged_into: snap.merged_into.clone(),
        created_at: snap.created_at,
        updated_at: snap.updated_at,
    }
}

fn snapshot_from_row(row: &TableRow) -> RowSnapshot {
    RowSnapshot {
        row_id: row.row_id.clone(),
        table_slug: row.table_slug.clone(),
        status: row.status.as_str().to_owned(),
        cells: row.cells_as_json(),
        source: row.source.clone(),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

fn row_from_snapshot(schema: &TableSchema, snap: &RowSnapshot) -> Result<TableRow, StoreError> {
    let status: RowStatus = snap.status.parse()?;
    let mut cells = BTreeMap::new();
    for (col_str, raw_val) in &snap.cells {
        let col_name = ColumnName::new(col_str)?;
        if let Some(col_def) = schema.column(&col_name)
            && let Some(cell) = CellValue::from_json(col_def, raw_val)?
        {
            cells.insert(col_name, cell);
        }
    }
    Ok(TableRow {
        row_id: snap.row_id.clone(),
        table_slug: snap.table_slug.clone(),
        status,
        cells,
        source: snap.source.clone(),
        created_at: snap.created_at,
        updated_at: snap.updated_at,
    })
}

fn rows_match_snapshot(
    schema: &TableSchema,
    current: &TableRow,
    expected: &RowSnapshot,
) -> Result<bool, StoreError> {
    let expected_row = row_from_snapshot(schema, expected)?;
    Ok(current.row_id == expected_row.row_id
        && current.table_slug == expected_row.table_slug
        && current.status == expected_row.status
        && current.source == expected_row.source
        && current.created_at == expected_row.created_at
        && current.updated_at == expected_row.updated_at
        && current.cells == expected_row.cells)
}

#[cfg(test)]
mod tests {
    use mnemosyne_core::{ClaimAttribution, EntryTypeCatalog, TempRef, seed_types};
    use mnemosyne_tables::{
        ColumnDef, ColumnType, CurrencyCode, TableReviewPolicy, TableSchemaFields, TableStatus,
    };
    use serde_json::json;

    use super::*;

    fn test_catalog() -> EntryTypeCatalog {
        EntryTypeCatalog::new(seed_types())
    }

    fn salary_schema() -> TableSchema {
        TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new("salary-history").unwrap(),
            title: Line::new("Salary History").unwrap(),
            description: "Salary records".to_owned(),
            sensitive: true,
            review_policy: TableReviewPolicy::PendingReview,
            status: TableStatus::Active,
            columns: vec![
                ColumnDef {
                    name: ColumnName::new("person_id").unwrap(),
                    column_type: ColumnType::EntityRef {
                        target_types: vec![mnemosyne_core::EntryTypeName::new("person").unwrap()],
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
        .unwrap()
    }

    #[tokio::test]
    async fn atomic_temp_ref_commit_and_one_call_revert_work_and_detect_conflicts() {
        let store = MemoryStore::open_in_memory().await.unwrap();
        store.migrate().await.unwrap();
        let catalog = test_catalog();
        store.create_table(salary_schema()).await.unwrap();

        let now = truncate_to_seconds(Utc::now());
        let chg_id = new_changeset_id().unwrap();
        let temp_person = TempRef::new("$new_person_1").unwrap();
        let changeset = ChangeSet {
            id: chg_id.clone(),
            status: ChangeSetStatus::PendingReview,
            source_kind: "cli".to_owned(),
            source_reference: "capture-1".to_owned(),
            raw_archive_hash: "a".repeat(64),
            summary: "Hire Elena at $110k".to_owned(),
            operations: vec![
                ChangeOp::CreateEntity {
                    temp_ref: Some(temp_person.clone()),
                    entry_type: mnemosyne_core::EntryTypeName::new("person").unwrap(),
                    title: Line::new("Elena Markosyan").unwrap(),
                    slug: None,
                    body: "Joined engineering team.".to_owned(),
                    sensitive: false,
                    attribution: ClaimAttribution::StatedByOwner,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::from([(
                        FieldName::new("role").unwrap(),
                        json!("Staff Engineer"),
                    )]),
                    aliases: Vec::new(),
                    sources: vec![Line::new("cli:capture-1").unwrap()],
                    valid_from: None,
                    quotes: vec!["Elena joined at $110k".to_owned()],
                },
                ChangeOp::InsertRow {
                    temp_ref: None,
                    table: TableSlug::new("salary-history").unwrap(),
                    cells: BTreeMap::from([
                        (
                            ColumnName::new("person_id").unwrap(),
                            json!("$new_person_1"),
                        ),
                        (ColumnName::new("amount").unwrap(), json!(110_000)),
                        (ColumnName::new("valid_from").unwrap(), json!("2026-02-01")),
                    ]),
                    source: Some(Line::new("cli:capture-1").unwrap()),
                    quotes: vec!["Elena joined at $110k".to_owned()],
                },
                ChangeOp::CreateNote {
                    temp_ref: None,
                    entry_type: mnemosyne_core::EntryTypeName::new("decision").unwrap(),
                    title: Line::new("Hire Elena").unwrap(),
                    slug: None,
                    body: "Approved hiring [[$new_person_1|Elena]] at $110k.".to_owned(),
                    sensitive: false,
                    attribution: ClaimAttribution::StatedByOwner,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::new(),
                    links: vec![EntityTarget::Temp(temp_person)],
                    sources: vec![Line::new("cli:capture-1").unwrap()],
                    quotes: vec!["Elena joined at $110k".to_owned()],
                },
            ],
            clarifications: Vec::new(),
            undo_log: None,
            created_at: now,
            updated_at: now,
        };

        store.insert_changeset(&changeset).await.unwrap();
        let applied = store
            .commit_changeset(&chg_id, None, &catalog, &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(applied.status, ChangeSetStatus::Applied);
        let undo = applied.undo_log.as_ref().unwrap();
        assert_eq!(undo.records.len(), 3);

        let elena_id = match &undo.records[0] {
            UndoRecord::CreatedEntry { after } => after.entry_id.clone(),
            other => panic!("expected CreatedEntry, got {other:?}"),
        };
        let row_id = match &undo.records[1] {
            UndoRecord::InsertedRow { after, .. } => after.row_id.clone(),
            other => panic!("expected InsertedRow, got {other:?}"),
        };
        let note_id = match &undo.records[2] {
            UndoRecord::CreatedEntry { after } => after.entry_id.clone(),
            other => panic!("expected CreatedEntry for note, got {other:?}"),
        };

        // Verify $new_person_1 was resolved across row AND note body wikilink.
        let dossier = store.entity_dossier(&elena_id).await.unwrap();
        assert_eq!(dossier.table_slices.len(), 1);
        assert_eq!(dossier.table_slices[0].rows[0].row_id, row_id);
        assert_eq!(dossier.backlinked_notes[0].entry.entry_id, note_id);
        assert!(
            dossier.backlinked_notes[0]
                .entry
                .body
                .contains(&format!("[[{elena_id}|Elena]]"))
        );

        // Revert restores exact prior state.
        let reverted = store.revert_changeset(&chg_id).await.unwrap();
        assert_eq!(reverted.status, ChangeSetStatus::Reverted);
        assert!(matches!(
            store.get_entry(&elena_id).await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store.get_entry(&note_id).await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store
                .get_row(&TableSlug::new("salary-history").unwrap(), &row_id)
                .await,
            Err(StoreError::NotFound(_))
        ));

        // Re-commit on a new changeset, modify row after apply -> revert must return Conflict.
        let chg_id_2 = new_changeset_id().unwrap();
        let mut cs2 = changeset.clone();
        cs2.id = chg_id_2.clone();
        let applied_2 = store
            .create_and_commit_changeset(cs2, &catalog, &BTreeMap::new())
            .await
            .unwrap();
        let row_id_2 = match &applied_2.undo_log.as_ref().unwrap().records[1] {
            UndoRecord::InsertedRow { after, .. } => after.row_id.clone(),
            _ => unreachable!(),
        };
        store
            .update_row(
                &TableSlug::new("salary-history").unwrap(),
                &row_id_2,
                BTreeMap::from([(ColumnName::new("amount").unwrap(), Some(json!(125_000)))]),
                None,
            )
            .await
            .unwrap();
        let conflict = store.revert_changeset(&chg_id_2).await;
        assert!(matches!(conflict, Err(StoreError::Conflict(_))));
    }

    #[tokio::test]
    async fn update_entity_and_update_row_revert_restores_exact_prior_state() {
        let store = MemoryStore::open_in_memory().await.unwrap();
        store.migrate().await.unwrap();
        let catalog = test_catalog();
        store.create_table(salary_schema()).await.unwrap();

        let aram = store
            .create_entry(
                NewEntry {
                    slug: None,
                    entry_type: mnemosyne_core::EntryTypeName::new("person").unwrap(),
                    title: Line::new("Aram").unwrap(),
                    status: LifecycleStatus::Active,
                    sensitive: false,
                    attribution: ClaimAttribution::StatedByOwner,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::from([(FieldName::new("role").unwrap(), json!("Engineer"))]),
                    sources: vec![Line::new("seed:1").unwrap()],
                    aliases: vec![mnemosyne_core::EntityAlias::new("Aramchik").unwrap()],
                    body: "Original bio.".to_owned(),
                    recorded_at: None,
                    valid_from: chrono::NaiveDate::from_ymd_opt(2025, 1, 1),
                },
                &catalog,
                None,
            )
            .await
            .unwrap();
        let row = store
            .insert_row(
                &TableSlug::new("salary-history").unwrap(),
                BTreeMap::from([
                    (
                        ColumnName::new("person_id").unwrap(),
                        json!(aram.entry_id.as_str()),
                    ),
                    (ColumnName::new("amount").unwrap(), json!(90_000)),
                    (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
                ]),
                None,
            )
            .await
            .unwrap();

        let now = truncate_to_seconds(Utc::now());
        let chg_id = new_changeset_id().unwrap();
        let cs = ChangeSet {
            id: chg_id.clone(),
            status: ChangeSetStatus::PendingReview,
            source_kind: "cli".to_owned(),
            source_reference: "update-1".to_owned(),
            raw_archive_hash: "b".repeat(64),
            summary: "Promote Aram".to_owned(),
            operations: vec![
                ChangeOp::UpdateEntity {
                    target: EntityTarget::Entry(aram.entry_id.clone()),
                    title: None,
                    body_append: Some("Promoted to CTO.".to_owned()),
                    body_replace: None,
                    sensitive: None,
                    stale_after: None,
                    fields: BTreeMap::from([(FieldName::new("role").unwrap(), Some(json!("CTO")))]),
                    add_aliases: vec![mnemosyne_core::EntityAlias::new("Chief").unwrap()],
                    add_sources: Vec::new(),
                    valid_from: chrono::NaiveDate::from_ymd_opt(2026, 1, 1),
                    quotes: Vec::new(),
                },
                ChangeOp::UpdateRow {
                    table: TableSlug::new("salary-history").unwrap(),
                    row_id: RowTarget::Row(row.row_id.clone()),
                    cells: BTreeMap::from([(
                        ColumnName::new("amount").unwrap(),
                        Some(json!(130_000)),
                    )]),
                    source: None,
                    quotes: Vec::new(),
                },
            ],
            clarifications: Vec::new(),
            undo_log: None,
            created_at: now,
            updated_at: now,
        };

        store
            .create_and_commit_changeset(cs, &catalog, &BTreeMap::new())
            .await
            .unwrap();

        let updated_aram = store.get_entry(&aram.entry_id).await.unwrap();
        assert_eq!(updated_aram.fields.get("role"), Some(&json!("CTO")));
        assert_eq!(
            store
                .entity_history(&aram.entry_id, Some(&FieldName::new("role").unwrap()), None)
                .await
                .unwrap()
                .len(),
            2
        );

        // Revert must restore exact prior entry, field history (1 open row), aliases, and salary row!
        store.revert_changeset(&chg_id).await.unwrap();
        let restored_aram = store.get_entry(&aram.entry_id).await.unwrap();
        assert_eq!(restored_aram, aram);
        let history = store
            .entity_history(&aram.entry_id, Some(&FieldName::new("role").unwrap()), None)
            .await
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].value, json!("Engineer"));
        assert_eq!(history[0].valid_to, None);

        let restored_row = store
            .get_row(&TableSlug::new("salary-history").unwrap(), &row.row_id)
            .await
            .unwrap();
        assert_eq!(restored_row, row);
    }

    #[tokio::test]
    async fn commit_changeset_deduplicates_same_type_entity_and_reverts_cleanly() {
        let store = MemoryStore::open_in_memory().await.unwrap();
        store.migrate().await.unwrap();
        let catalog = test_catalog();
        let now = truncate_to_seconds(Utc::now());

        let first_id = new_changeset_id().unwrap();
        let first_cs = ChangeSet {
            id: first_id.clone(),
            status: ChangeSetStatus::PendingReview,
            source_kind: "web".to_owned(),
            source_reference: "part-1".to_owned(),
            raw_archive_hash: "c".repeat(64),
            summary: "Create Ephen org".to_owned(),
            operations: vec![ChangeOp::CreateEntity {
                temp_ref: None,
                entry_type: mnemosyne_core::EntryTypeName::new("organization").unwrap(),
                title: Line::new("Ephen").unwrap(),
                slug: None,
                body: "Initial org note.".to_owned(),
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::from([(FieldName::new("city").unwrap(), json!("Yerevan"))]),
                aliases: vec![mnemosyne_core::EntityAlias::new("Ephen Org").unwrap()],
                sources: vec![Line::new("web:part-1").unwrap()],
                valid_from: chrono::NaiveDate::from_ymd_opt(2026, 1, 1),
                quotes: Vec::new(),
            }],
            clarifications: Vec::new(),
            undo_log: None,
            created_at: now,
            updated_at: now,
        };
        store
            .create_and_commit_changeset(first_cs, &catalog, &BTreeMap::new())
            .await
            .unwrap();

        let first_ephen = match store.resolve_entity("Ephen", None).await.unwrap() {
            ResolveEntityOutcome::Exact { entity } => {
                store.get_entry(&entity.entry_id).await.unwrap()
            }
            other => panic!("expected Exact Ephen after first commit, got {other:?}"),
        };

        // Second ChangeSet tries to create the same organization title again.
        let second_id = new_changeset_id().unwrap();
        let second_cs = ChangeSet {
            id: second_id.clone(),
            status: ChangeSetStatus::PendingReview,
            source_kind: "web".to_owned(),
            source_reference: "part-2".to_owned(),
            raw_archive_hash: "d".repeat(64),
            summary: "Duplicate Ephen org".to_owned(),
            operations: vec![ChangeOp::CreateEntity {
                temp_ref: Some(TempRef::new("$ephen_dup").unwrap()),
                entry_type: mnemosyne_core::EntryTypeName::new("organization").unwrap(),
                title: Line::new("Ephen").unwrap(),
                slug: None,
                body: "Second org detail.".to_owned(),
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::from([(FieldName::new("focus").unwrap(), json!("Automation"))]),
                aliases: vec![mnemosyne_core::EntityAlias::new("Ephen Inc").unwrap()],
                sources: vec![Line::new("web:part-2").unwrap()],
                valid_from: chrono::NaiveDate::from_ymd_opt(2026, 2, 1),
                quotes: Vec::new(),
            }],
            clarifications: Vec::new(),
            undo_log: None,
            created_at: now,
            updated_at: now,
        };
        store
            .create_and_commit_changeset(second_cs, &catalog, &BTreeMap::new())
            .await
            .unwrap();

        let after_second = match store.resolve_entity("Ephen", None).await.unwrap() {
            ResolveEntityOutcome::Exact { entity } => {
                store.get_entry(&entity.entry_id).await.unwrap()
            }
            other => panic!("expected single Exact Ephen after dedup commit, got {other:?}"),
        };
        assert_eq!(after_second.entry_id, first_ephen.entry_id);
        assert!(after_second.body.contains("Initial org note."));
        assert!(after_second.body.contains("Second org detail."));
        assert_eq!(after_second.fields.get("city"), Some(&json!("Yerevan")));
        assert_eq!(after_second.fields.get("focus"), Some(&json!("Automation")));
        assert!(after_second.aliases.iter().any(|a| a == "ephen org"));
        assert!(after_second.aliases.iter().any(|a| a == "ephen inc"));
        assert!(after_second.sources.iter().any(|s| s == "web:part-1"));
        assert!(after_second.sources.iter().any(|s| s == "web:part-2"));

        // Reverting second ChangeSet restores first_ephen cleanly.
        store.revert_changeset(&second_id).await.unwrap();
        let restored = store.get_entry(&first_ephen.entry_id).await.unwrap();
        assert_eq!(restored, first_ephen);
    }
}
