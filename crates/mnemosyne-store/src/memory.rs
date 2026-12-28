use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use mnemosyne_core::{
    ClaimAttribution, EntityAlias, EntryId, EntrySlug, EntryType, EntryTypeCatalog, EntryTypeName,
    FieldName, LifecycleStatus, normalize_alias,
};
use mnemosyne_okf::{extract_links, rewrite_links};
use serde_json::Value as JsonValue;
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::StoreError;
use crate::model::{
    BacklinkView, EntityCandidate, EntryDetail, EntryLinkView, EntryRecord, EntryUpdate,
    FieldHistoryRecord, GraphQueryOptions, HardForgetReport, MemoryGraph, MemoryGraphEdge,
    MemoryGraphNode, MergeEntitiesReport, NewEntry, ResolveEntityOutcome, SearchHit, SearchQuery,
};
use crate::ranking::{
    bm25_term_score, combine_hybrid_score, cosine_similarity, decode_vector_le, encode_vector_le,
};
use crate::tokenizer::{build_snippet, tokenize, weighted_term_frequencies};

const MIGRATIONS: &[(i64, &str)] = &[(1, include_str!("../../../migrations/0001_memory_v2.sql"))];

const SNIPPET_MAX_CHARS: usize = 180;
const LINK_KIND_WIKILINK: &str = "wikilink";

/// Generates a new canonical `ent_<26-char-ulid>` identifier.
pub fn new_entry_id() -> Result<EntryId, StoreError> {
    let timestamp_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| StoreError::Random(error.to_string()))?;
    Ok(EntryId::from_parts(timestamp_ms, random))
}

/// Builds the text fed to an embedding model for an entry.
pub fn embedding_input_for_entry(
    title: &str,
    aliases: &[String],
    fields: &BTreeMap<String, JsonValue>,
    body: &str,
) -> String {
    let mut parts = vec![title.to_owned()];
    if !aliases.is_empty() {
        parts.push(aliases.join(", "));
    }
    let mut field_lines = Vec::new();
    for (key, value) in fields {
        match value {
            JsonValue::String(text) if !text.trim().is_empty() => {
                field_lines.push(format!("{key}: {text}"));
            }
            JsonValue::Number(number) => {
                field_lines.push(format!("{key}: {number}"));
            }
            JsonValue::Bool(flag) => {
                field_lines.push(format!("{key}: {flag}"));
            }
            _ => {}
        }
    }
    if !field_lines.is_empty() {
        parts.push(field_lines.join("\n"));
    }
    if !body.trim().is_empty() {
        parts.push(body.to_owned());
    }
    parts.join("\n\n")
}

/// Canonical Turso SQLite store (`memory.turso`) for Mnemosyne v2.
pub struct MemoryStore {
    database: Database,
    pub(crate) connection: Mutex<Connection>,
}

impl MemoryStore {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let path_text = path.to_string_lossy().into_owned();
        let database = Builder::new_local(&path_text)
            .experimental_vacuum(true)
            .build()
            .await?;
        let connection = database.connect()?;
        let _ = connection.execute("PRAGMA foreign_keys = ON", ()).await;
        Ok(Self {
            database,
            connection: Mutex::new(connection),
        })
    }

    pub async fn open_in_memory() -> Result<Self, StoreError> {
        let database = Builder::new_local(":memory:")
            .experimental_vacuum(true)
            .build()
            .await?;
        let connection = database.connect()?;
        let _ = connection.execute("PRAGMA foreign_keys = ON", ()).await;
        Ok(Self {
            database,
            connection: Mutex::new(connection),
        })
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub async fn migrate(&self) -> Result<(), StoreError> {
        let connection = self.connection.lock().await;
        let _ = connection.execute("PRAGMA foreign_keys = ON", ()).await;
        connection
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await?;

        for &(version, sql) in MIGRATIONS {
            let mut rows = connection
                .query(
                    "SELECT version FROM schema_migrations WHERE version = ?1",
                    [Value::Integer(version)],
                )
                .await?;
            if rows.next().await?.is_some() {
                continue;
            }
            drop(rows);

            execute_sql_script(&connection, sql).await?;
            let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [Value::Integer(version), Value::Text(now)],
                )
                .await?;
        }
        Ok(())
    }

    pub async fn create_entry(
        &self,
        new_entry: NewEntry,
        catalog: &EntryTypeCatalog,
        embedding: Option<&[f32]>,
    ) -> Result<EntryRecord, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::create_entry_locked(&connection, new_entry, catalog, embedding).await
        })
        .await
    }

    pub(crate) async fn create_entry_locked(
        connection: &Connection,
        new_entry: NewEntry,
        catalog: &EntryTypeCatalog,
        embedding: Option<&[f32]>,
    ) -> Result<EntryRecord, StoreError> {
        let type_def = require_type(catalog, &new_entry.entry_type)?.clone();
        if new_entry.status == LifecycleStatus::Inbox {
            return Err(StoreError::InvalidInput(
                "`inbox` status is not valid for canonical entries".to_owned(),
            ));
        }

        let entry_id = new_entry_id()?;
        let now = truncate_to_seconds(new_entry.recorded_at.unwrap_or_else(Utc::now));
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let valid_from = new_entry.valid_from.unwrap_or_else(|| now.date_naive());
        let valid_from_text = valid_from.format("%Y-%m-%d").to_string();

        let fields: BTreeMap<String, JsonValue> = new_entry
            .fields
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        let sources: Vec<String> = new_entry.sources.into_iter().map(String::from).collect();
        let explicit_aliases: Vec<String> = dedup_normalized_aliases(
            new_entry
                .aliases
                .iter()
                .map(|alias| alias.normalized())
                .collect(),
        );
        let title = new_entry.title.to_string();
        let (token_count, term_frequencies) = weighted_term_frequencies(
            &title,
            type_def.name.as_str(),
            &explicit_aliases,
            &fields,
            &new_entry.body,
        );

        let record = EntryRecord {
            entry_id: entry_id.clone(),
            slug: new_entry.slug,
            entry_type: new_entry.entry_type,
            is_entity: type_def.identifiable,
            title,
            status: new_entry.status,
            sensitive: new_entry.sensitive,
            attribution: new_entry.attribution,
            author: new_entry.author.map(String::from),
            stale_after: new_entry.stale_after,
            fields,
            sources,
            aliases: explicit_aliases,
            body: new_entry.body,
            token_count,
            merged_into: None,
            created_at: now,
            updated_at: now,
        };

        if let Some(slug) = &record.slug
            && Self::slug_in_use(connection, slug.as_str(), None).await?
        {
            return Err(StoreError::AlreadyExists(format!(
                "entry slug `{slug}` already exists"
            )));
        }

        Self::insert_entry_row(connection, &record).await?;
        if record.is_entity {
            Self::write_entity_aliases(
                connection,
                &record.entry_id,
                &record.title,
                &record.aliases,
                &type_def,
                &record.fields,
                true,
            )
            .await?;
        }

        let primary_source = record.sources.first().map(String::as_str);
        for spec in &type_def.tracked_fields {
            if spec.track_history
                && let Some(value) = record.fields.get(spec.name.as_str())
                && !value.is_null()
            {
                Self::insert_history_row(
                    connection,
                    &record.entry_id,
                    spec.name.as_str(),
                    value,
                    Some(&valid_from_text),
                    None,
                    primary_source,
                    &now_text,
                )
                .await?;
            }
        }

        Self::rebuild_entry_links_from_body(connection, &record.entry_id, &record.body).await?;
        Self::write_entry_terms(connection, &record.entry_id, &term_frequencies).await?;
        Self::replace_entry_embedding(connection, &record.entry_id, embedding).await?;
        Ok(record)
    }

    pub async fn get_entry(&self, entry_id: &EntryId) -> Result<EntryRecord, StoreError> {
        let connection = self.connection.lock().await;
        Self::fetch_entry_locked(&connection, entry_id).await
    }

    pub async fn get_entry_by_slug(&self, slug: &EntrySlug) -> Result<EntryRecord, StoreError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT entry_id FROM entries WHERE slug = ?1",
                [Value::Text(slug.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!("no entry with slug `{slug}`")));
        };
        let id = EntryId::new(&row.get::<String>(0)?)?;
        drop(rows);
        Self::fetch_entry_locked(&connection, &id).await
    }

    pub async fn get_entry_detail(&self, entry_id: &EntryId) -> Result<EntryDetail, StoreError> {
        let connection = self.connection.lock().await;
        let entry = Self::fetch_entry_locked(&connection, entry_id).await?;
        let (outgoing_links, backlinks) =
            Self::fetch_entry_links_locked(&connection, entry_id).await?;
        Ok(EntryDetail {
            entry,
            outgoing_links,
            backlinks,
        })
    }

    /// Lists all entries with their outgoing links and backlinks, ordered by `entry_id`.
    pub async fn list_all_entry_details(
        &self,
        include_archived: bool,
    ) -> Result<Vec<EntryDetail>, StoreError> {
        let connection = self.connection.lock().await;
        let sql = if include_archived {
            "SELECT entry_id FROM entries ORDER BY entry_id ASC"
        } else {
            "SELECT entry_id FROM entries WHERE status != 'archived' ORDER BY entry_id ASC"
        };
        let mut rows = connection.query(sql, ()).await?;
        let mut entry_ids = Vec::new();
        while let Some(row) = rows.next().await? {
            entry_ids.push(EntryId::new(&row.get::<String>(0)?)?);
        }
        drop(rows);

        let mut details = Vec::with_capacity(entry_ids.len());
        for entry_id in entry_ids {
            let entry = Self::fetch_entry_locked(&connection, &entry_id).await?;
            let (outgoing_links, backlinks) =
                Self::fetch_entry_links_locked(&connection, &entry_id).await?;
            details.push(EntryDetail {
                entry,
                outgoing_links,
                backlinks,
            });
        }
        Ok(details)
    }

    pub(crate) async fn fetch_entry_links_locked(
        connection: &Connection,
        entry_id: &EntryId,
    ) -> Result<(Vec<EntryLinkView>, Vec<BacklinkView>), StoreError> {
        let mut outgoing_links = Vec::new();
        let mut rows = connection
            .query(
                "SELECT l.target_id, l.link_kind, e.entry_id, e.title
                 FROM entry_links l
                 LEFT JOIN entries e ON e.entry_id = l.target_id
                 WHERE l.source_id = ?1
                 ORDER BY l.position ASC",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let target: String = row.get(0)?;
            let link_kind: String = row.get(1)?;
            let resolved_raw: Option<String> = row.get(2)?;
            let target_title: Option<String> = row.get(3)?;
            let resolved_id = resolved_raw
                .as_deref()
                .and_then(|raw| EntryId::new(raw).ok());
            outgoing_links.push(EntryLinkView {
                target,
                resolved_id,
                target_title,
                link_kind,
            });
        }
        drop(rows);

        let mut backlinks = Vec::new();
        let mut seen_backlinks = BTreeSet::new();
        let mut rows = connection
            .query(
                "SELECT l.source_id, e.title, e.entry_type, l.link_kind
                 FROM entry_links l
                 JOIN entries e ON e.entry_id = l.source_id
                 WHERE l.target_id = ?1 AND l.source_id != ?1 AND e.status != 'archived'
                 ORDER BY l.source_id ASC, l.link_kind ASC",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let source_id = EntryId::new(&row.get::<String>(0)?)?;
            let source_title: String = row.get(1)?;
            let source_type = EntryTypeName::new(&row.get::<String>(2)?)?;
            let link_kind: String = row.get(3)?;
            if seen_backlinks.insert((source_id.clone(), link_kind.clone())) {
                backlinks.push(BacklinkView {
                    source_id,
                    source_title,
                    source_type,
                    link_kind,
                });
            }
        }

        Ok((outgoing_links, backlinks))
    }

    pub async fn update_entry(
        &self,
        entry_id: &EntryId,
        update: EntryUpdate,
        catalog: &EntryTypeCatalog,
        embedding: Option<&[f32]>,
    ) -> Result<EntryRecord, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::update_entry_locked(&connection, entry_id, update, catalog, embedding).await
        })
        .await
    }

    pub(crate) async fn update_entry_locked(
        connection: &Connection,
        entry_id: &EntryId,
        update: EntryUpdate,
        catalog: &EntryTypeCatalog,
        embedding: Option<&[f32]>,
    ) -> Result<EntryRecord, StoreError> {
        if let Some(ref entry_type) = update.entry_type {
            require_type(catalog, entry_type)?;
        }
        if update.status == Some(LifecycleStatus::Inbox) {
            return Err(StoreError::InvalidInput(
                "`inbox` status is not valid for canonical entries".to_owned(),
            ));
        }

        let now = truncate_to_seconds(update.recorded_at.unwrap_or_else(Utc::now));
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let effective_date = update.valid_from.unwrap_or_else(|| now.date_naive());
        let effective_date_text = effective_date.format("%Y-%m-%d").to_string();

        let current = Self::fetch_entry_locked(connection, entry_id).await?;
        let next_status = match update.status {
            Some(wanted) if wanted == current.status => current.status,
            Some(wanted) => current.status.transition(wanted)?,
            None => current.status,
        };

        let next_entry_type = update
            .entry_type
            .clone()
            .unwrap_or_else(|| current.entry_type.clone());
        let type_def = require_type(catalog, &next_entry_type)?.clone();

        let mut next_slug = current.slug.clone();
        if let Some(slug_patch) = update.slug {
            slug_patch.apply(&mut next_slug);
        }
        if let Some(ref slug) = next_slug
            && Self::slug_in_use(connection, slug.as_str(), Some(entry_id)).await?
        {
            return Err(StoreError::AlreadyExists(format!(
                "entry slug `{slug}` already exists"
            )));
        }

        let mut next_author = current.author.clone();
        if let Some(author_patch) = update.author {
            match author_patch {
                crate::model::FieldPatch::Set(line) => next_author = Some(line.to_string()),
                crate::model::FieldPatch::Clear => next_author = None,
            }
        }

        let mut next_stale_after = current.stale_after;
        if let Some(stale_patch) = update.stale_after {
            stale_patch.apply(&mut next_stale_after);
        }

        let mut next_fields = current.fields.clone();
        for (field_name, field_value) in update.fields {
            match field_value {
                Some(value) if !value.is_null() => {
                    next_fields.insert(field_name.to_string(), value);
                }
                _ => {
                    next_fields.remove(field_name.as_str());
                }
            }
        }

        let next_sources = match update.sources {
            Some(sources) => sources.into_iter().map(String::from).collect(),
            None => current.sources.clone(),
        };
        let replace_explicit_aliases = update.aliases.is_some();
        let next_aliases = match update.aliases {
            Some(aliases) => {
                dedup_normalized_aliases(aliases.iter().map(EntityAlias::normalized).collect())
            }
            None => current.aliases.clone(),
        };
        let next_title = update
            .title
            .map(String::from)
            .unwrap_or_else(|| current.title.clone());
        let next_body = update.body.unwrap_or_else(|| current.body.clone());

        let (token_count, term_frequencies) = weighted_term_frequencies(
            &next_title,
            type_def.name.as_str(),
            &next_aliases,
            &next_fields,
            &next_body,
        );

        let updated = EntryRecord {
            entry_id: current.entry_id.clone(),
            slug: next_slug,
            entry_type: next_entry_type,
            is_entity: type_def.identifiable,
            title: next_title,
            status: next_status,
            sensitive: update.sensitive.unwrap_or(current.sensitive),
            attribution: update.attribution.unwrap_or(current.attribution),
            author: next_author,
            stale_after: next_stale_after,
            fields: next_fields,
            sources: next_sources,
            aliases: next_aliases,
            body: next_body,
            token_count,
            merged_into: current.merged_into.clone(),
            created_at: current.created_at,
            updated_at: now,
        };

        Self::update_entry_row(connection, &updated).await?;

        if updated.is_entity {
            Self::write_entity_aliases(
                connection,
                &updated.entry_id,
                &updated.title,
                &updated.aliases,
                &type_def,
                &updated.fields,
                replace_explicit_aliases,
            )
            .await?;
        } else {
            connection
                .execute(
                    "DELETE FROM entity_aliases WHERE entry_id = ?1",
                    [Value::Text(updated.entry_id.as_str().to_owned())],
                )
                .await?;
        }

        let primary_source = updated.sources.first().map(String::as_str);
        Self::sync_tracked_field_history(
            connection,
            &updated.entry_id,
            &type_def,
            &current.fields,
            &updated.fields,
            &effective_date_text,
            primary_source,
            &now_text,
        )
        .await?;

        Self::rebuild_entry_links_from_body(connection, &updated.entry_id, &updated.body).await?;
        Self::write_entry_terms(connection, &updated.entry_id, &term_frequencies).await?;
        Self::replace_entry_embedding(connection, &updated.entry_id, embedding).await?;
        Ok(updated)
    }

    pub async fn archive_entry(&self, entry_id: &EntryId) -> Result<EntryRecord, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut record = Self::fetch_entry_locked(&connection, entry_id).await?;
            if record.status == LifecycleStatus::Archived {
                return Ok(record);
            }
            record.status = record.status.transition(LifecycleStatus::Archived)?;
            record.updated_at = now;
            connection
                .execute(
                    "UPDATE entries SET status = ?1, updated_at = ?2 WHERE entry_id = ?3",
                    [
                        Value::Text(record.status.as_str().to_owned()),
                        Value::Text(now_text),
                        Value::Text(entry_id.as_str().to_owned()),
                    ],
                )
                .await?;
            Ok(record)
        })
        .await
    }

    pub async fn hard_forget_entry(
        &self,
        entry_id: &EntryId,
    ) -> Result<HardForgetReport, StoreError> {
        let report = {
            let connection = self.connection.lock().await;
            let report = Self::in_transaction(&connection, async {
                let _ = Self::fetch_entry_locked(&connection, entry_id).await?;
                let id_param = || [Value::Text(entry_id.as_str().to_owned())];

                let mut dangling = Vec::new();
                let mut rows = connection
                    .query(
                        "SELECT DISTINCT source_id FROM entry_links
                         WHERE target_id = ?1 AND source_id != ?1
                         ORDER BY source_id ASC",
                        id_param(),
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    dangling.push(EntryId::new(&row.get::<String>(0)?)?);
                }
                drop(rows);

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

                Ok(HardForgetReport {
                    entry_id: entry_id.clone(),
                    dangling_links_from: dangling,
                })
            })
            .await?;

            // Reclaim deleted bytes outside the transaction.
            connection.execute("VACUUM", ()).await?;
            report
        };

        Ok(report)
    }

    pub async fn resolve_entity(
        &self,
        query: &str,
        entry_type: Option<&EntryTypeName>,
    ) -> Result<ResolveEntityOutcome, StoreError> {
        self.resolve_entity_with_hints(query, entry_type, &[]).await
    }

    pub async fn resolve_entity_with_hints(
        &self,
        query: &str,
        entry_type: Option<&EntryTypeName>,
        context_hints: &[String],
    ) -> Result<ResolveEntityOutcome, StoreError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(ResolveEntityOutcome::NotFound);
        }

        let connection = self.connection.lock().await;
        Self::resolve_entity_locked(&connection, trimmed, entry_type, context_hints).await
    }

    pub(crate) async fn resolve_entity_locked(
        connection: &Connection,
        trimmed: &str,
        entry_type: Option<&EntryTypeName>,
        context_hints: &[String],
    ) -> Result<ResolveEntityOutcome, StoreError> {
        // Direct ID lookup when query is an `ent_<ulid>`.
        if let Ok(direct_id) = EntryId::new(trimmed) {
            if let Ok(record) = Self::fetch_entry_locked(connection, &direct_id).await
                && record.is_entity
                && record.status != LifecycleStatus::Archived
                && entry_type.is_none_or(|wanted| &record.entry_type == wanted)
            {
                return Ok(ResolveEntityOutcome::Exact {
                    entity: candidate_from_record(record),
                });
            }
            return Ok(ResolveEntityOutcome::NotFound);
        }

        let normalized_query = normalize_alias(trimmed);
        let query_tokens = alpha_tokens(&normalized_query);

        // Load active identifiable entities (+ aliases) matching optional entry_type.
        let mut candidates_by_id: BTreeMap<EntryId, LoadedEntityCandidate> = BTreeMap::new();
        let mut rows =
            match entry_type {
                Some(kind) => connection
                    .query(
                        "SELECT entry_id, slug, entry_type, title, status, sensitive, fields_json
                         FROM entries
                         WHERE is_entity = 1 AND status != 'archived' AND entry_type = ?1
                         ORDER BY entry_id ASC",
                        [Value::Text(kind.as_str().to_owned())],
                    )
                    .await?,
                None => connection
                    .query(
                        "SELECT entry_id, slug, entry_type, title, status, sensitive, fields_json
                         FROM entries
                         WHERE is_entity = 1 AND status != 'archived'
                         ORDER BY entry_id ASC",
                        (),
                    )
                    .await?,
            };
        while let Some(row) = rows.next().await? {
            let entry_id = EntryId::new(&row.get::<String>(0)?)?;
            let slug = row
                .get::<Option<String>>(1)?
                .map(|raw| EntrySlug::new(&raw))
                .transpose()?;
            let entry_type = EntryTypeName::new(&row.get::<String>(2)?)?;
            let title: String = row.get(3)?;
            let status: LifecycleStatus = row.get::<String>(4)?.parse()?;
            let sensitive = row.get::<i64>(5)? != 0;
            let fields: BTreeMap<String, JsonValue> = serde_json::from_str(&row.get::<String>(6)?)?;
            let mut all_tokens: BTreeSet<String> = alpha_tokens(&title).into_iter().collect();
            if let Some(ref slug_val) = slug {
                all_tokens.extend(alpha_tokens(slug_val.as_str()));
            }
            candidates_by_id.insert(
                entry_id.clone(),
                LoadedEntityCandidate {
                    candidate: EntityCandidate {
                        entry_id,
                        slug,
                        entry_type,
                        title,
                        status,
                        sensitive,
                        fields,
                        aliases: Vec::new(),
                    },
                    normalized_aliases: BTreeSet::new(),
                    all_tokens,
                },
            );
        }
        drop(rows);

        if candidates_by_id.is_empty() {
            return Ok(ResolveEntityOutcome::NotFound);
        }

        let mut alias_rows = connection
            .query(
                "SELECT entry_id, alias_normalized, alias_kind FROM entity_aliases",
                (),
            )
            .await?;
        while let Some(row) = alias_rows.next().await? {
            let Ok(entry_id) = EntryId::new(&row.get::<String>(0)?) else {
                continue;
            };
            let Some(loaded) = candidates_by_id.get_mut(&entry_id) else {
                continue;
            };
            let alias_normalized: String = row.get(1)?;
            let alias_kind: String = row.get(2)?;
            loaded.all_tokens.extend(alpha_tokens(&alias_normalized));
            loaded.normalized_aliases.insert(alias_normalized.clone());
            if alias_kind == "alias" {
                loaded.candidate.aliases.push(alias_normalized);
            }
        }
        drop(alias_rows);

        for loaded in candidates_by_id.values_mut() {
            loaded.candidate.aliases.sort();
        }

        // Tier 1: exact normalized match against title, explicit aliases, or match_key fields.
        let mut exact_matches: Vec<EntityCandidate> = candidates_by_id
            .values()
            .filter(|loaded| loaded.normalized_aliases.contains(&normalized_query))
            .map(|loaded| loaded.candidate.clone())
            .collect();

        if exact_matches.len() == 1 {
            return Ok(ResolveEntityOutcome::Exact {
                entity: exact_matches.remove(0),
            });
        }
        if exact_matches.len() > 1 {
            return Self::disambiguate_with_hints_locked(connection, exact_matches, context_hints)
                .await;
        }

        // Tier 2: composite token match across title + aliases + match_key fields + slug.
        if !query_tokens.is_empty() {
            let mut token_matches: Vec<EntityCandidate> = candidates_by_id
                .into_values()
                .filter(|loaded| {
                    query_tokens
                        .iter()
                        .all(|token| loaded.all_tokens.contains(token))
                })
                .map(|loaded| loaded.candidate)
                .collect();
            if token_matches.len() == 1 {
                return Ok(ResolveEntityOutcome::Exact {
                    entity: token_matches.remove(0),
                });
            }
            if token_matches.len() > 1 {
                return Self::disambiguate_with_hints_locked(
                    connection,
                    token_matches,
                    context_hints,
                )
                .await;
            }
        }

        Ok(ResolveEntityOutcome::NotFound)
    }

    async fn disambiguate_with_hints_locked(
        connection: &Connection,
        candidates: Vec<EntityCandidate>,
        context_hints: &[String],
    ) -> Result<ResolveEntityOutcome, StoreError> {
        let parsed_hints: Vec<Vec<String>> = context_hints
            .iter()
            .map(|hint| alpha_tokens(hint))
            .filter(|tokens| !tokens.is_empty())
            .collect();
        if parsed_hints.is_empty() || candidates.len() <= 1 {
            return Ok(ResolveEntityOutcome::Ambiguous { candidates });
        }

        let mut scored: Vec<(usize, EntityCandidate)> = Vec::with_capacity(candidates.len());
        let mut max_score = 0usize;
        for candidate in candidates {
            let context_tokens =
                Self::collect_candidate_context_tokens_locked(connection, &candidate).await?;
            let score = parsed_hints
                .iter()
                .filter(|hint_tokens| {
                    hint_tokens
                        .iter()
                        .all(|token| context_tokens.contains(token))
                })
                .count();
            if score > max_score {
                max_score = score;
            }
            scored.push((score, candidate));
        }

        if max_score == 0 {
            return Ok(ResolveEntityOutcome::Ambiguous {
                candidates: scored.into_iter().map(|(_, candidate)| candidate).collect(),
            });
        }

        let mut winners: Vec<EntityCandidate> = scored
            .into_iter()
            .filter(|(score, _)| *score == max_score)
            .map(|(_, candidate)| candidate)
            .collect();
        if winners.len() == 1 {
            Ok(ResolveEntityOutcome::Exact {
                entity: winners.remove(0),
            })
        } else {
            Ok(ResolveEntityOutcome::Ambiguous {
                candidates: winners,
            })
        }
    }

    async fn collect_candidate_context_tokens_locked(
        connection: &Connection,
        candidate: &EntityCandidate,
    ) -> Result<BTreeSet<String>, StoreError> {
        let mut tokens: BTreeSet<String> = BTreeSet::new();
        tokens.extend(alpha_tokens(&candidate.title));
        if let Some(ref slug) = candidate.slug {
            tokens.extend(alpha_tokens(slug.as_str()));
        }
        for alias in &candidate.aliases {
            tokens.extend(alpha_tokens(alias));
        }
        for value in candidate.fields.values() {
            for text in match_values_from_json(value) {
                tokens.extend(alpha_tokens(&text));
            }
        }

        // Candidate body and linked entities via `entry_links`.
        if let Ok(entry) = Self::fetch_entry_locked(connection, &candidate.entry_id).await {
            tokens.extend(alpha_tokens(&entry.body));
        }
        let mut linked_rows = connection
            .query(
                "SELECT e.entry_id, e.title
                 FROM entry_links l
                 JOIN entries e ON (e.entry_id = l.target_id OR e.entry_id = l.source_id)
                 WHERE (l.source_id = ?1 OR l.target_id = ?1)
                   AND e.entry_id != ?1
                   AND e.status != 'archived'",
                [Value::Text(candidate.entry_id.as_str().to_owned())],
            )
            .await?;
        let mut linked_ids = Vec::new();
        while let Some(row) = linked_rows.next().await? {
            linked_ids.push(row.get::<String>(0)?);
            tokens.extend(alpha_tokens(&row.get::<String>(1)?));
        }
        drop(linked_rows);

        // Sibling entities sharing active relational table rows (`table_refs`, e.g. `org-memberships`).
        let mut sibling_rows = connection
            .query(
                "SELECT DISTINCT e.entry_id, e.title, e.fields_json
                 FROM table_refs r1
                 JOIN table_refs r2
                   ON r2.source_table = r1.source_table
                  AND r2.source_row_id = r1.source_row_id
                 JOIN entries e ON e.entry_id = r2.target_id
                 WHERE r1.target_kind = 'entity'
                   AND r1.target_id = ?1
                   AND r1.source_status = 'active'
                   AND r2.target_kind = 'entity'
                   AND r2.target_id != ?1
                   AND r2.source_status = 'active'
                   AND e.status != 'archived'",
                [Value::Text(candidate.entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = sibling_rows.next().await? {
            linked_ids.push(row.get::<String>(0)?);
            tokens.extend(alpha_tokens(&row.get::<String>(1)?));
            if let Ok(fields) =
                serde_json::from_str::<BTreeMap<String, JsonValue>>(&row.get::<String>(2)?)
            {
                for val in fields.values() {
                    for text in match_values_from_json(val) {
                        tokens.extend(alpha_tokens(&text));
                    }
                }
            }
        }
        drop(sibling_rows);

        for linked_id in linked_ids {
            let mut alias_rows = connection
                .query(
                    "SELECT alias_normalized FROM entity_aliases WHERE entry_id = ?1",
                    [Value::Text(linked_id)],
                )
                .await?;
            while let Some(row) = alias_rows.next().await? {
                tokens.extend(alpha_tokens(&row.get::<String>(0)?));
            }
        }

        Ok(tokens)
    }

    /// Scans `text` for active identifiable entity titles/aliases (length >= 2)
    /// that could serve as context hints when disambiguating ambiguous mentions.
    pub async fn extract_known_entity_hints(&self, text: &str) -> Result<Vec<String>, StoreError> {
        let text_tokens: BTreeSet<String> = alpha_tokens(text).into_iter().collect();
        if text_tokens.is_empty() {
            return Ok(Vec::new());
        }
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT title FROM entries WHERE is_entity = 1 AND status != 'archived'",
                (),
            )
            .await?;
        let mut hints = BTreeSet::new();
        while let Some(row) = rows.next().await? {
            let title: String = row.get(0)?;
            let title_tokens = alpha_tokens(&title);
            if !title_tokens.is_empty()
                && title_tokens.iter().any(|t| t.chars().count() >= 2)
                && title_tokens.iter().all(|t| text_tokens.contains(t))
            {
                hints.insert(title);
            }
        }
        Ok(hints.into_iter().collect())
    }

    pub async fn entity_history(
        &self,
        entry_id: &EntryId,
        field: Option<&FieldName>,
        as_of: Option<NaiveDate>,
    ) -> Result<Vec<FieldHistoryRecord>, StoreError> {
        let connection = self.connection.lock().await;
        let _ = Self::fetch_entry_locked(&connection, entry_id).await?;
        Self::fetch_field_history_locked(&connection, entry_id, field, as_of).await
    }

    pub(crate) async fn fetch_field_history_locked(
        connection: &Connection,
        entry_id: &EntryId,
        field: Option<&FieldName>,
        as_of: Option<NaiveDate>,
    ) -> Result<Vec<FieldHistoryRecord>, StoreError> {
        let mut rows = match (field, as_of) {
            (Some(field_name), Some(date)) => {
                let date_str = date.format("%Y-%m-%d").to_string();
                connection
                    .query(
                        "SELECT history_id, entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                         FROM entity_field_history
                         WHERE entry_id = ?1 AND field_name = ?2
                           AND (valid_from IS NULL OR valid_from <= ?3)
                           AND (valid_to IS NULL OR valid_to > ?3)
                         ORDER BY history_id ASC",
                        [
                            Value::Text(entry_id.as_str().to_owned()),
                            Value::Text(field_name.as_str().to_owned()),
                            Value::Text(date_str),
                        ],
                    )
                    .await?
            }
            (Some(field_name), None) => {
                connection
                    .query(
                        "SELECT history_id, entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                         FROM entity_field_history
                         WHERE entry_id = ?1 AND field_name = ?2
                         ORDER BY history_id ASC",
                        [
                            Value::Text(entry_id.as_str().to_owned()),
                            Value::Text(field_name.as_str().to_owned()),
                        ],
                    )
                    .await?
            }
            (None, Some(date)) => {
                let date_str = date.format("%Y-%m-%d").to_string();
                connection
                    .query(
                        "SELECT history_id, entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                         FROM entity_field_history
                         WHERE entry_id = ?1
                           AND (valid_from IS NULL OR valid_from <= ?2)
                           AND (valid_to IS NULL OR valid_to > ?2)
                         ORDER BY history_id ASC",
                        [
                            Value::Text(entry_id.as_str().to_owned()),
                            Value::Text(date_str),
                        ],
                    )
                    .await?
            }
            (None, None) => {
                connection
                    .query(
                        "SELECT history_id, entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                         FROM entity_field_history
                         WHERE entry_id = ?1
                         ORDER BY history_id ASC",
                        [Value::Text(entry_id.as_str().to_owned())],
                    )
                    .await?
            }
        };

        let mut records = Vec::new();
        while let Some(row) = rows.next().await? {
            let history_id: i64 = row.get(0)?;
            let row_entry_id = EntryId::new(&row.get::<String>(1)?)?;
            let field_name = FieldName::new(&row.get::<String>(2)?)?;
            let value: JsonValue = serde_json::from_str(&row.get::<String>(3)?)?;
            let valid_from = row
                .get::<Option<String>>(4)?
                .as_deref()
                .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok());
            let valid_to = row
                .get::<Option<String>>(5)?
                .as_deref()
                .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok());
            let source: Option<String> = row.get(6)?;
            let recorded_at = DateTime::parse_from_rfc3339(&row.get::<String>(7)?)
                .map_err(|error| {
                    StoreError::InvalidInput(format!("invalid recorded_at timestamp: {error}"))
                })?
                .with_timezone(&Utc);
            records.push(FieldHistoryRecord {
                history_id,
                entry_id: row_entry_id,
                field_name,
                value,
                valid_from,
                valid_to,
                source,
                recorded_at,
            });
        }
        Ok(records)
    }

    pub async fn merge_entities(
        &self,
        source_id: &EntryId,
        target_id: &EntryId,
        merged_body: Option<&str>,
        catalog: &EntryTypeCatalog,
        target_embedding: Option<&[f32]>,
    ) -> Result<MergeEntitiesReport, StoreError> {
        if source_id == target_id {
            return Err(StoreError::InvalidInput(
                "cannot merge an entity into itself".to_owned(),
            ));
        }

        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let today_text = now.date_naive().format("%Y-%m-%d").to_string();

        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let source = Self::fetch_entry_locked(&connection, source_id).await?;
            let target = Self::fetch_entry_locked(&connection, target_id).await?;
            if source.status == LifecycleStatus::Archived || source.merged_into.is_some() {
                return Err(StoreError::Conflict(format!(
                    "source entity `{source_id}` is already archived or merged"
                )));
            }
            if target.status == LifecycleStatus::Archived || target.merged_into.is_some() {
                return Err(StoreError::Conflict(format!(
                    "cannot merge into archived entity `{target_id}`"
                )));
            }

            let target_type = require_type(catalog, &target.entry_type)?.clone();

            // 1. Merge aliases + add source.title as alias on target.
            let mut merged_aliases_set: BTreeSet<String> = target.aliases.iter().cloned().collect();
            for alias in &source.aliases {
                merged_aliases_set.insert(alias.clone());
            }
            let normalized_source_title = normalize_alias(&source.title);
            if !normalized_source_title.is_empty()
                && normalized_source_title != normalize_alias(&target.title)
            {
                merged_aliases_set.insert(normalized_source_title);
            }
            // Also preserve any match_field rows from source onto target.
            let mut source_alias_rows = connection
                .query(
                    "SELECT alias_normalized, alias_kind FROM entity_aliases WHERE entry_id = ?1",
                    [Value::Text(source_id.as_str().to_owned())],
                )
                .await?;
            let mut extra_match_fields = Vec::new();
            while let Some(row) = source_alias_rows.next().await? {
                let norm: String = row.get(0)?;
                let kind: String = row.get(1)?;
                if kind == "alias" {
                    merged_aliases_set.insert(norm);
                } else if kind == "match_field" {
                    extra_match_fields.push(norm);
                }
            }
            drop(source_alias_rows);

            let merged_aliases: Vec<String> = merged_aliases_set.into_iter().collect();

            // 2. Merge fields_json (target wins on conflict; differing source fields preserved in history).
            let mut merged_fields = target.fields.clone();
            let merge_source_label = format!("merged:{source_id}");
            for (key, source_value) in &source.fields {
                if source_value.is_null() {
                    continue;
                }
                match merged_fields.get(key) {
                    None => {
                        merged_fields.insert(key.clone(), source_value.clone());
                        if target_type
                            .tracked_fields
                            .iter()
                            .any(|spec| spec.name.as_str() == key && spec.track_history)
                        {
                            let valid_from_text =
                                source.created_at.date_naive().format("%Y-%m-%d").to_string();
                            Self::insert_history_row(
                                &connection,
                                target_id,
                                key,
                                source_value,
                                Some(&valid_from_text),
                                None,
                                Some(&merge_source_label),
                                &now_text,
                            )
                            .await?;
                        }
                    }
                    Some(target_value) if target_value != source_value => {
                        let valid_from_text =
                            source.created_at.date_naive().format("%Y-%m-%d").to_string();
                        Self::insert_history_row(
                            &connection,
                            target_id,
                            key,
                            source_value,
                            Some(&valid_from_text),
                            Some(&today_text),
                            Some(&merge_source_label),
                            &now_text,
                        )
                        .await?;
                    }
                    Some(_) => {}
                }
            }

            // 3. Merge sources and body.
            let mut merged_sources = target.sources.clone();
            for item in &source.sources {
                if !merged_sources.contains(item) {
                    merged_sources.push(item.clone());
                }
            }
            let combined_body = match merged_body {
                Some(explicit) => explicit.to_owned(),
                None if source.body.trim().is_empty() => target.body.clone(),
                None if target.body.trim().is_empty() => source.body.clone(),
                None => format!("{}\n\n{}", target.body.trim_end(), source.body),
            };
            let next_body = rewrite_entry_id_links(&combined_body, source_id, target_id);

            let (token_count, term_frequencies) = weighted_term_frequencies(
                &target.title,
                target.entry_type.as_str(),
                &merged_aliases,
                &merged_fields,
                &next_body,
            );

            let next_target = EntryRecord {
                entry_id: target.entry_id.clone(),
                slug: target.slug.clone(),
                entry_type: target.entry_type.clone(),
                is_entity: target.is_entity,
                title: target.title.clone(),
                status: target.status,
                sensitive: target.sensitive || source.sensitive,
                attribution: target.attribution,
                author: target.author.clone(),
                stale_after: target.stale_after,
                fields: merged_fields,
                sources: merged_sources,
                aliases: merged_aliases.clone(),
                body: next_body,
                token_count,
                merged_into: target.merged_into.clone(),
                created_at: target.created_at,
                updated_at: now,
            };

            Self::update_entry_row(&connection, &next_target).await?;
            if next_target.is_entity {
                Self::write_entity_aliases(
                    &connection,
                    target_id,
                    &next_target.title,
                    &next_target.aliases,
                    &target_type,
                    &next_target.fields,
                    true,
                )
                .await?;
                for match_norm in extra_match_fields {
                    connection
                        .execute(
                            "INSERT OR IGNORE INTO entity_aliases (entry_id, alias_normalized, alias_kind)
                             VALUES (?1, ?2, 'match_field')",
                            [
                                Value::Text(target_id.as_str().to_owned()),
                                Value::Text(match_norm),
                            ],
                        )
                        .await?;
                }
            }
            Self::rebuild_entry_links_from_body(&connection, target_id, &next_target.body).await?;
            Self::write_entry_terms(&connection, target_id, &term_frequencies).await?;
            if let Some(vector) = target_embedding {
                Self::replace_entry_embedding(&connection, target_id, Some(vector)).await?;
            }

            // 4. Rewrite [[source_id...]] in all other entries' bodies and entry_links.
            let mut other_rows = connection
                .query(
                    "SELECT entry_id FROM entries WHERE entry_id NOT IN (?1, ?2)",
                    [
                        Value::Text(source_id.as_str().to_owned()),
                        Value::Text(target_id.as_str().to_owned()),
                    ],
                )
                .await?;
            let mut other_ids = Vec::new();
            while let Some(row) = other_rows.next().await? {
                other_ids.push(EntryId::new(&row.get::<String>(0)?)?);
            }
            drop(other_rows);

            let mut updated_entries = Vec::new();
            let mut links_rewritten = 0usize;
            for other_id in other_ids {
                let mut other = Self::fetch_entry_locked(&connection, &other_id).await?;
                let rewritten = rewrite_entry_id_links(&other.body, source_id, target_id);
                let link_count_before = extract_links(&other.body)
                    .iter()
                    .filter(|written| EntryId::new(written).ok().as_ref() == Some(source_id))
                    .count();
                if rewritten != other.body || link_count_before > 0 {
                    links_rewritten += link_count_before;
                    other.body = rewritten;
                    other.updated_at = now;
                    let (other_tokens, other_freqs) = weighted_term_frequencies(
                        &other.title,
                        other.entry_type.as_str(),
                        &other.aliases,
                        &other.fields,
                        &other.body,
                    );
                    other.token_count = other_tokens;
                    Self::update_entry_row(&connection, &other).await?;
                    Self::rebuild_entry_links_from_body(&connection, &other.entry_id, &other.body)
                        .await?;
                    Self::write_entry_terms(&connection, &other.entry_id, &other_freqs).await?;
                    updated_entries.push(other.entry_id);
                }
            }

            // Rewrite any remaining non-wikilink entry_links (e.g. field_ref / contested_by).
            let mut non_wiki_rows = connection
                .query(
                    "SELECT source_id, link_kind, position, label
                     FROM entry_links
                     WHERE target_id = ?1 AND link_kind != ?2",
                    [
                        Value::Text(source_id.as_str().to_owned()),
                        Value::Text(LINK_KIND_WIKILINK.to_owned()),
                    ],
                )
                .await?;
            let mut non_wiki_links = Vec::new();
            while let Some(row) = non_wiki_rows.next().await? {
                non_wiki_links.push((
                    row.get::<String>(0)?,
                    row.get::<String>(1)?,
                    row.get::<i64>(2)?,
                    row.get::<Option<String>>(3)?,
                ));
            }
            drop(non_wiki_rows);

            for (src_id, link_kind, position, label) in non_wiki_links {
                connection
                    .execute(
                        "DELETE FROM entry_links
                         WHERE source_id = ?1 AND target_id = ?2 AND link_kind = ?3 AND position = ?4",
                        [
                            Value::Text(src_id.clone()),
                            Value::Text(source_id.as_str().to_owned()),
                            Value::Text(link_kind.clone()),
                            Value::Integer(position),
                        ],
                    )
                    .await?;
                connection
                    .execute(
                        "INSERT OR IGNORE INTO entry_links (source_id, target_id, label, link_kind, position)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        [
                            Value::Text(src_id),
                            Value::Text(target_id.as_str().to_owned()),
                            optional_text(label.as_deref()),
                            Value::Text(link_kind),
                            Value::Integer(position),
                        ],
                    )
                    .await?;
                links_rewritten += 1;
            }

            // 5. Rewrite all EntityRef / MultiEntityRef cells across tbl_* and table_refs.
            let table_rows_rewritten = crate::tables::rewrite_table_entity_refs_locked(
                &connection,
                source_id,
                target_id,
                &now_text,
            )
            .await?;

            // 6. Archive source with merged_into = target_id.
            connection
                .execute(
                    "UPDATE entries
                     SET status = 'archived', merged_into = ?1, updated_at = ?2
                     WHERE entry_id = ?3",
                    [
                        Value::Text(target_id.as_str().to_owned()),
                        Value::Text(now_text),
                        Value::Text(source_id.as_str().to_owned()),
                    ],
                )
                .await?;

            Ok(MergeEntitiesReport {
                source_id: source_id.clone(),
                target_id: target_id.clone(),
                target: next_target,
                merged_aliases,
                updated_entries,
                links_rewritten,
                table_rows_rewritten,
            })
        })
        .await
    }

    pub async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, StoreError> {
        if query.limit == 0 {
            return Ok(Vec::new());
        }

        let query_terms: BTreeSet<String> = tokenize(&query.text).into_iter().collect();
        let has_lexical_terms = !query_terms.is_empty();
        let query_vector = query
            .query_embedding
            .as_deref()
            .filter(|vector| !vector.is_empty());
        let has_query_vector = query_vector.is_some();

        let connection = self.connection.lock().await;

        let mut rows = connection
            .query(
                "SELECT COUNT(*), COALESCE(SUM(token_count), 0) FROM entries",
                (),
            )
            .await?;
        let (total_docs, total_tokens) = match rows.next().await? {
            Some(row) => (
                row.get::<i64>(0)?.max(0) as usize,
                row.get::<i64>(1)?.max(0) as usize,
            ),
            None => (0, 0),
        };
        drop(rows);
        if total_docs == 0 {
            return Ok(Vec::new());
        }
        let average_doc_tokens = (total_tokens as f64 / total_docs as f64).max(1.0);

        let mut postings_by_term: BTreeMap<String, Vec<(String, f64)>> = BTreeMap::new();
        for term in &query_terms {
            let mut rows = connection
                .query(
                    "SELECT entry_id, weighted_frequency FROM entry_terms WHERE term = ?1",
                    [Value::Text(term.clone())],
                )
                .await?;
            let mut postings = Vec::new();
            while let Some(row) = rows.next().await? {
                postings.push((row.get::<String>(0)?, row.get::<f64>(1)?));
            }
            postings_by_term.insert(term.clone(), postings);
        }

        let mut vector_scores: BTreeMap<String, f64> = BTreeMap::new();
        if let Some(target_vector) = query_vector {
            let mut rows = connection
                .query("SELECT entry_id, vector_le FROM entry_embeddings", ())
                .await?;
            while let Some(row) = rows.next().await? {
                let id_text: String = row.get(0)?;
                let raw_blob: Vec<u8> = row.get(1)?;
                let stored_vector = decode_vector_le(&raw_blob)?;
                if let Some(similarity) = cosine_similarity(target_vector, &stored_vector)
                    && similarity > 0.0
                {
                    vector_scores.insert(id_text, similarity);
                }
            }
        }

        let mut stored_entries: BTreeMap<String, StoredSearchRow> = BTreeMap::new();
        let mut rows = connection
            .query(
                "SELECT entry_id, slug, entry_type, is_entity, title, status, sensitive, stale_after, body, token_count
                 FROM entries",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let id_text: String = row.get(0)?;
            let slug = row
                .get::<Option<String>>(1)?
                .map(|raw| EntrySlug::new(&raw))
                .transpose()?;
            let stale_after_raw: Option<String> = row.get(7)?;
            let token_count: i64 = row.get(9)?;
            stored_entries.insert(
                id_text,
                StoredSearchRow {
                    slug,
                    entry_type: row.get(2)?,
                    is_entity: row.get::<i64>(3)? != 0,
                    title: row.get(4)?,
                    status: row.get(5)?,
                    sensitive: row.get::<i64>(6)? != 0,
                    stale_after: stale_after_raw
                        .as_deref()
                        .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()),
                    body: row.get(8)?,
                    token_count: token_count.max(1) as usize,
                },
            );
        }
        drop(rows);

        let mut raw_bm25_scores: BTreeMap<String, f64> = BTreeMap::new();
        for postings in postings_by_term.values() {
            let matching_docs = postings.len();
            for (id_text, weighted_frequency) in postings {
                if let Some(entry_row) = stored_entries.get(id_text) {
                    let contribution = bm25_term_score(
                        *weighted_frequency,
                        entry_row.token_count,
                        average_doc_tokens,
                        total_docs,
                        matching_docs,
                    );
                    *raw_bm25_scores.entry(id_text.clone()).or_insert(0.0) += contribution;
                }
            }
        }

        let mut hits = Vec::new();
        for (id_text, entry_row) in stored_entries {
            if entry_row.status == "archived" && !query.include_archived {
                continue;
            }
            if let Some(want_entity) = query.is_entity
                && entry_row.is_entity != want_entity
            {
                continue;
            }
            if !query.entry_types.is_empty()
                && !query
                    .entry_types
                    .iter()
                    .any(|allowed| allowed == &entry_row.entry_type)
            {
                continue;
            }

            let raw_bm25 = raw_bm25_scores.get(&id_text).copied().unwrap_or(0.0);
            let vector_similarity = vector_scores.get(&id_text).copied();

            let matched = match (has_lexical_terms, has_query_vector) {
                (true, false) => raw_bm25 > 0.0,
                (false, true) => vector_similarity.unwrap_or(0.0) > 0.0,
                (true, true) => raw_bm25 > 0.0 || vector_similarity.unwrap_or(0.0) > 0.0,
                (false, false) => true,
            };
            if !matched {
                continue;
            }

            let breakdown = combine_hybrid_score(
                raw_bm25,
                has_lexical_terms,
                vector_similarity,
                has_query_vector,
                &entry_row.status,
                entry_row.stale_after,
                query.as_of_date,
            );
            hits.push(SearchHit {
                entry_id: EntryId::new(&id_text)?,
                slug: entry_row.slug,
                entry_type: entry_row.entry_type,
                is_entity: entry_row.is_entity,
                title: entry_row.title,
                status: entry_row.status,
                sensitive: entry_row.sensitive,
                stale_after: entry_row.stale_after,
                snippet: build_snippet(&entry_row.body, SNIPPET_MAX_CHARS),
                score: breakdown.final_score,
                breakdown,
            });
        }

        hits.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.entry_id.cmp(&right.entry_id))
        });
        hits.truncate(query.limit);
        Ok(hits)
    }

    /// Lists non-archived entries whose effective date (`fields.date` if present,
    /// otherwise `created_at` date) falls within `[from_date, to_date]`.
    pub async fn list_entries_in_date_range(
        &self,
        from_date: NaiveDate,
        to_date: NaiveDate,
        limit: usize,
    ) -> Result<Vec<EntryRecord>, StoreError> {
        if limit == 0 || from_date > to_date {
            return Ok(Vec::new());
        }
        let from_str = from_date.format("%Y-%m-%d").to_string();
        let to_str = to_date.format("%Y-%m-%d").to_string();
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT entry_id
                 FROM entries
                 WHERE status != 'archived'
                   AND COALESCE(
                       CASE
                           WHEN json_valid(fields_json) AND json_type(fields_json, '$.date') = 'text'
                           THEN substr(json_extract(fields_json, '$.date'), 1, 10)
                           ELSE NULL
                       END,
                       substr(created_at, 1, 10)
                   ) BETWEEN ?1 AND ?2
                 ORDER BY COALESCE(
                       CASE
                           WHEN json_valid(fields_json) AND json_type(fields_json, '$.date') = 'text'
                           THEN substr(json_extract(fields_json, '$.date'), 1, 10)
                           ELSE NULL
                       END,
                       substr(created_at, 1, 10)
                   ) ASC, created_at ASC
                 LIMIT ?3",
                [
                    Value::Text(from_str),
                    Value::Text(to_str),
                    Value::Integer(limit as i64),
                ],
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(EntryId::new(&row.get::<String>(0)?)?);
        }
        drop(rows);

        let mut records = Vec::with_capacity(ids.len());
        for entry_id in ids {
            records.push(Self::fetch_entry_locked(&connection, &entry_id).await?);
        }
        Ok(records)
    }

    pub async fn graph(&self, options: GraphQueryOptions) -> Result<MemoryGraph, StoreError> {
        let connection = self.connection.lock().await;
        let mut entry_rows = connection
            .query(
                "SELECT entry_id, slug, entry_type, is_entity, title, status
                 FROM entries
                 ORDER BY entry_id ASC",
                (),
            )
            .await?;

        let mut nodes = Vec::new();
        let mut known_ids: BTreeSet<String> = BTreeSet::new();
        let mut shown_ids: BTreeSet<String> = BTreeSet::new();
        let mut slug_to_id: BTreeMap<String, String> = BTreeMap::new();

        while let Some(row) = entry_rows.next().await? {
            let id_text: String = row.get(0)?;
            let slug: Option<String> = row.get(1)?;
            let entry_type: String = row.get(2)?;
            let is_entity = row.get::<i64>(3)? != 0;
            let title: String = row.get(4)?;
            let status: String = row.get(5)?;
            let shown = options.include_archived || status != LifecycleStatus::Archived.as_str();
            known_ids.insert(id_text.clone());
            if let Some(ref slug_value) = slug {
                slug_to_id.insert(slug_value.clone(), id_text.clone());
            }
            if shown {
                shown_ids.insert(id_text.clone());
                nodes.push(MemoryGraphNode {
                    id: id_text.clone(),
                    entry_id: Some(EntryId::new(&id_text)?),
                    slug,
                    entry_type: Some(entry_type),
                    is_entity,
                    title: Some(title),
                    status: Some(status),
                    missing: false,
                });
            }
        }
        drop(entry_rows);

        let mut link_rows = connection
            .query(
                "SELECT DISTINCT source_id, target_id, link_kind
                 FROM entry_links
                 ORDER BY source_id ASC, target_id ASC, link_kind ASC",
                (),
            )
            .await?;
        let mut edges = BTreeSet::new();
        let mut missing_targets = BTreeSet::new();
        while let Some(row) = link_rows.next().await? {
            let source_id: String = row.get(0)?;
            let raw_target: String = row.get(1)?;
            let link_kind: String = row.get(2)?;
            if !shown_ids.contains(&source_id) {
                continue;
            }
            let resolved_target = if known_ids.contains(&raw_target) {
                if !shown_ids.contains(&raw_target) {
                    continue;
                }
                raw_target
            } else if let Some(by_slug) = slug_to_id.get(&raw_target) {
                if !shown_ids.contains(by_slug) {
                    continue;
                }
                by_slug.clone()
            } else {
                missing_targets.insert(raw_target.clone());
                raw_target
            };

            if resolved_target != source_id {
                edges.insert(MemoryGraphEdge {
                    source: source_id,
                    target: resolved_target,
                    link_kind,
                });
            }
        }
        drop(link_rows);

        for missing_id in missing_targets {
            nodes.push(MemoryGraphNode {
                id: missing_id,
                entry_id: None,
                slug: None,
                entry_type: None,
                is_entity: false,
                title: None,
                status: None,
                missing: true,
            });
        }

        Ok(MemoryGraph {
            nodes,
            edges: edges.into_iter().collect(),
        })
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    pub(crate) async fn fetch_entry_locked(
        connection: &Connection,
        entry_id: &EntryId,
    ) -> Result<EntryRecord, StoreError> {
        let mut rows = connection
            .query(
                "SELECT entry_id, slug, entry_type, is_entity, title, status, sensitive,
                        attribution, author, stale_after, fields_json, sources_json,
                        body, token_count, merged_into, created_at, updated_at
                 FROM entries WHERE entry_id = ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!("no entry `{entry_id}`")));
        };

        let row_id = EntryId::new(&row.get::<String>(0)?)?;
        let slug = row
            .get::<Option<String>>(1)?
            .map(|raw| EntrySlug::new(&raw))
            .transpose()?;
        let entry_type = EntryTypeName::new(&row.get::<String>(2)?)?;
        let is_entity = row.get::<i64>(3)? != 0;
        let title: String = row.get(4)?;
        let status: LifecycleStatus = row.get::<String>(5)?.parse()?;
        let sensitive = row.get::<i64>(6)? != 0;
        let attribution: ClaimAttribution = row
            .get::<String>(7)?
            .parse()
            .map_err(|error| StoreError::InvalidInput(format!("attribution: {error}")))?;
        let author: Option<String> = row.get(8)?;
        let stale_after = row
            .get::<Option<String>>(9)?
            .as_deref()
            .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok());
        let fields: BTreeMap<String, JsonValue> = serde_json::from_str(&row.get::<String>(10)?)?;
        let sources: Vec<String> = serde_json::from_str(&row.get::<String>(11)?)?;
        let body: String = row.get(12)?;
        let token_count = row.get::<i64>(13)?.max(0) as usize;
        let merged_into = row
            .get::<Option<String>>(14)?
            .map(|raw| EntryId::new(&raw))
            .transpose()?;
        let created_at = DateTime::parse_from_rfc3339(&row.get::<String>(15)?)
            .map_err(|error| StoreError::InvalidInput(format!("created_at: {error}")))?
            .with_timezone(&Utc);
        let updated_at = DateTime::parse_from_rfc3339(&row.get::<String>(16)?)
            .map_err(|error| StoreError::InvalidInput(format!("updated_at: {error}")))?
            .with_timezone(&Utc);
        drop(rows);

        let mut aliases = Vec::new();
        let mut alias_rows = connection
            .query(
                "SELECT alias_normalized FROM entity_aliases
                 WHERE entry_id = ?1 AND alias_kind = 'alias'
                 ORDER BY alias_normalized ASC",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        while let Some(alias_row) = alias_rows.next().await? {
            aliases.push(alias_row.get::<String>(0)?);
        }

        Ok(EntryRecord {
            entry_id: row_id,
            slug,
            entry_type,
            is_entity,
            title,
            status,
            sensitive,
            attribution,
            author,
            stale_after,
            fields,
            sources,
            aliases,
            body,
            token_count,
            merged_into,
            created_at,
            updated_at,
        })
    }

    async fn slug_in_use(
        connection: &Connection,
        slug: &str,
        excluding: Option<&EntryId>,
    ) -> Result<bool, StoreError> {
        let mut rows = match excluding {
            Some(entry_id) => {
                connection
                    .query(
                        "SELECT 1 FROM entries WHERE slug = ?1 AND entry_id != ?2 LIMIT 1",
                        [
                            Value::Text(slug.to_owned()),
                            Value::Text(entry_id.as_str().to_owned()),
                        ],
                    )
                    .await?
            }
            None => {
                connection
                    .query(
                        "SELECT 1 FROM entries WHERE slug = ?1 LIMIT 1",
                        [Value::Text(slug.to_owned())],
                    )
                    .await?
            }
        };
        Ok(rows.next().await?.is_some())
    }

    pub(crate) async fn insert_entry_row(
        connection: &Connection,
        record: &EntryRecord,
    ) -> Result<(), StoreError> {
        let fields_json = serde_json::to_string(&record.fields)?;
        let sources_json = serde_json::to_string(&record.sources)?;
        let stale_after = record
            .stale_after
            .map(|date| date.format("%Y-%m-%d").to_string());
        let created_at = record.created_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let updated_at = record.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "INSERT INTO entries (
                    entry_id, slug, entry_type, is_entity, title, status, sensitive,
                    attribution, author, stale_after, fields_json, sources_json,
                    body, token_count, merged_into, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                [
                    Value::Text(record.entry_id.as_str().to_owned()),
                    optional_text(record.slug.as_ref().map(EntrySlug::as_str)),
                    Value::Text(record.entry_type.as_str().to_owned()),
                    Value::Integer(i64::from(record.is_entity)),
                    Value::Text(record.title.clone()),
                    Value::Text(record.status.as_str().to_owned()),
                    Value::Integer(i64::from(record.sensitive)),
                    Value::Text(record.attribution.as_str().to_owned()),
                    optional_text(record.author.as_deref()),
                    optional_text(stale_after.as_deref()),
                    Value::Text(fields_json),
                    Value::Text(sources_json),
                    Value::Text(record.body.clone()),
                    Value::Integer(record.token_count as i64),
                    optional_text(record.merged_into.as_ref().map(EntryId::as_str)),
                    Value::Text(created_at),
                    Value::Text(updated_at),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn update_entry_row(
        connection: &Connection,
        record: &EntryRecord,
    ) -> Result<(), StoreError> {
        let fields_json = serde_json::to_string(&record.fields)?;
        let sources_json = serde_json::to_string(&record.sources)?;
        let stale_after = record
            .stale_after
            .map(|date| date.format("%Y-%m-%d").to_string());
        let updated_at = record.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "UPDATE entries SET
                    slug = ?1,
                    entry_type = ?2,
                    is_entity = ?3,
                    title = ?4,
                    status = ?5,
                    sensitive = ?6,
                    attribution = ?7,
                    author = ?8,
                    stale_after = ?9,
                    fields_json = ?10,
                    sources_json = ?11,
                    body = ?12,
                    token_count = ?13,
                    merged_into = ?14,
                    updated_at = ?15
                 WHERE entry_id = ?16",
                [
                    optional_text(record.slug.as_ref().map(EntrySlug::as_str)),
                    Value::Text(record.entry_type.as_str().to_owned()),
                    Value::Integer(i64::from(record.is_entity)),
                    Value::Text(record.title.clone()),
                    Value::Text(record.status.as_str().to_owned()),
                    Value::Integer(i64::from(record.sensitive)),
                    Value::Text(record.attribution.as_str().to_owned()),
                    optional_text(record.author.as_deref()),
                    optional_text(stale_after.as_deref()),
                    Value::Text(fields_json),
                    Value::Text(sources_json),
                    Value::Text(record.body.clone()),
                    Value::Integer(record.token_count as i64),
                    optional_text(record.merged_into.as_ref().map(EntryId::as_str)),
                    Value::Text(updated_at),
                    Value::Text(record.entry_id.as_str().to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn write_entity_aliases(
        connection: &Connection,
        entry_id: &EntryId,
        title: &str,
        explicit_aliases: &[String],
        type_def: &EntryType,
        fields: &BTreeMap<String, JsonValue>,
        replace_explicit_aliases: bool,
    ) -> Result<(), StoreError> {
        if replace_explicit_aliases {
            connection
                .execute(
                    "DELETE FROM entity_aliases WHERE entry_id = ?1",
                    [Value::Text(entry_id.as_str().to_owned())],
                )
                .await?;
            for alias in explicit_aliases {
                let normalized = normalize_alias(alias);
                if !normalized.is_empty() {
                    connection
                        .execute(
                            "INSERT OR IGNORE INTO entity_aliases (entry_id, alias_normalized, alias_kind)
                             VALUES (?1, ?2, 'alias')",
                            [
                                Value::Text(entry_id.as_str().to_owned()),
                                Value::Text(normalized),
                            ],
                        )
                        .await?;
                }
            }
        } else {
            connection
                .execute(
                    "DELETE FROM entity_aliases WHERE entry_id = ?1 AND alias_kind IN ('title', 'match_field')",
                    [Value::Text(entry_id.as_str().to_owned())],
                )
                .await?;
        }

        let normalized_title = normalize_alias(title);
        if !normalized_title.is_empty() {
            connection
                .execute(
                    "INSERT OR IGNORE INTO entity_aliases (entry_id, alias_normalized, alias_kind)
                     VALUES (?1, ?2, 'title')",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Text(normalized_title),
                    ],
                )
                .await?;
        }

        for spec in &type_def.tracked_fields {
            if !spec.match_key {
                continue;
            }
            let Some(value) = fields.get(spec.name.as_str()) else {
                continue;
            };
            for candidate in match_values_from_json(value) {
                let normalized = normalize_alias(&candidate);
                if !normalized.is_empty() {
                    connection
                        .execute(
                            "INSERT OR IGNORE INTO entity_aliases (entry_id, alias_normalized, alias_kind)
                             VALUES (?1, ?2, 'match_field')",
                            [
                                Value::Text(entry_id.as_str().to_owned()),
                                Value::Text(normalized),
                            ],
                        )
                        .await?;
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn sync_tracked_field_history(
        connection: &Connection,
        entry_id: &EntryId,
        type_def: &EntryType,
        old_fields: &BTreeMap<String, JsonValue>,
        new_fields: &BTreeMap<String, JsonValue>,
        effective_date: &str,
        source: Option<&str>,
        recorded_at: &str,
    ) -> Result<(), StoreError> {
        for spec in &type_def.tracked_fields {
            if !spec.track_history {
                continue;
            }
            let field_name = spec.name.as_str();
            let old_val = old_fields.get(field_name).filter(|value| !value.is_null());
            let new_val = new_fields.get(field_name).filter(|value| !value.is_null());

            match (old_val, new_val) {
                (None, Some(added)) => {
                    Self::close_open_history_rows(connection, entry_id, field_name, effective_date)
                        .await?;
                    Self::insert_history_row(
                        connection,
                        entry_id,
                        field_name,
                        added,
                        Some(effective_date),
                        None,
                        source,
                        recorded_at,
                    )
                    .await?;
                }
                (Some(previous), Some(next)) if previous != next => {
                    Self::close_open_history_rows(connection, entry_id, field_name, effective_date)
                        .await?;
                    Self::insert_history_row(
                        connection,
                        entry_id,
                        field_name,
                        next,
                        Some(effective_date),
                        None,
                        source,
                        recorded_at,
                    )
                    .await?;
                }
                (Some(_), None) => {
                    Self::close_open_history_rows(connection, entry_id, field_name, effective_date)
                        .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn close_open_history_rows(
        connection: &Connection,
        entry_id: &EntryId,
        field_name: &str,
        valid_to: &str,
    ) -> Result<(), StoreError> {
        connection
            .execute(
                "UPDATE entity_field_history
                 SET valid_to = ?1
                 WHERE entry_id = ?2 AND field_name = ?3 AND valid_to IS NULL",
                [
                    Value::Text(valid_to.to_owned()),
                    Value::Text(entry_id.as_str().to_owned()),
                    Value::Text(field_name.to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_history_row(
        connection: &Connection,
        entry_id: &EntryId,
        field_name: &str,
        value: &JsonValue,
        valid_from: Option<&str>,
        valid_to: Option<&str>,
        source: Option<&str>,
        recorded_at: &str,
    ) -> Result<(), StoreError> {
        let value_json = serde_json::to_string(value)?;
        connection
            .execute(
                "INSERT INTO entity_field_history (
                    entry_id, field_name, value_json, valid_from, valid_to, source, recorded_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                [
                    Value::Text(entry_id.as_str().to_owned()),
                    Value::Text(field_name.to_owned()),
                    Value::Text(value_json),
                    optional_text(valid_from),
                    optional_text(valid_to),
                    optional_text(source),
                    Value::Text(recorded_at.to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn rebuild_entry_links_from_body(
        connection: &Connection,
        entry_id: &EntryId,
        body: &str,
    ) -> Result<(), StoreError> {
        connection
            .execute(
                "DELETE FROM entry_links WHERE source_id = ?1 AND link_kind = ?2",
                [
                    Value::Text(entry_id.as_str().to_owned()),
                    Value::Text(LINK_KIND_WIKILINK.to_owned()),
                ],
            )
            .await?;
        for (position, raw_target) in extract_links(body).into_iter().enumerate() {
            let normalized_target = match EntryId::new(&raw_target) {
                Ok(target_id) => target_id.into(),
                Err(_) => raw_target.trim().to_owned(),
            };
            connection
                .execute(
                    "INSERT INTO entry_links (source_id, target_id, label, link_kind, position)
                     VALUES (?1, ?2, NULL, ?3, ?4)",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Text(normalized_target),
                        Value::Text(LINK_KIND_WIKILINK.to_owned()),
                        Value::Integer(position as i64),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    async fn write_entry_terms(
        connection: &Connection,
        entry_id: &EntryId,
        frequencies: &BTreeMap<String, f64>,
    ) -> Result<(), StoreError> {
        connection
            .execute(
                "DELETE FROM entry_terms WHERE entry_id = ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        for (term, weighted_frequency) in frequencies {
            connection
                .execute(
                    "INSERT INTO entry_terms (term, entry_id, weighted_frequency)
                     VALUES (?1, ?2, ?3)",
                    [
                        Value::Text(term.clone()),
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Real(*weighted_frequency),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    async fn replace_entry_embedding(
        connection: &Connection,
        entry_id: &EntryId,
        embedding: Option<&[f32]>,
    ) -> Result<(), StoreError> {
        connection
            .execute(
                "DELETE FROM entry_embeddings WHERE entry_id = ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        if let Some(vector) = embedding
            && !vector.is_empty()
        {
            connection
                .execute(
                    "INSERT INTO entry_embeddings (entry_id, dimensions, vector_le)
                     VALUES (?1, ?2, ?3)",
                    [
                        Value::Text(entry_id.as_str().to_owned()),
                        Value::Integer(vector.len() as i64),
                        Value::Blob(encode_vector_le(vector)),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn in_transaction<T>(
        connection: &Connection,
        work: impl Future<Output = Result<T, StoreError>>,
    ) -> Result<T, StoreError> {
        connection.execute("BEGIN", ()).await?;
        match work.await {
            Ok(value) => {
                connection.execute("COMMIT", ()).await?;
                Ok(value)
            }
            Err(error) => {
                let _ = connection.execute("ROLLBACK", ()).await;
                Err(error)
            }
        }
    }
}

struct LoadedEntityCandidate {
    candidate: EntityCandidate,
    normalized_aliases: BTreeSet<String>,
    all_tokens: BTreeSet<String>,
}

struct StoredSearchRow {
    slug: Option<EntrySlug>,
    entry_type: String,
    is_entity: bool,
    title: String,
    status: String,
    sensitive: bool,
    stale_after: Option<NaiveDate>,
    body: String,
    token_count: usize,
}

fn candidate_from_record(record: EntryRecord) -> EntityCandidate {
    EntityCandidate {
        entry_id: record.entry_id,
        slug: record.slug,
        entry_type: record.entry_type,
        title: record.title,
        status: record.status,
        sensitive: record.sensitive,
        fields: record.fields,
        aliases: record.aliases,
    }
}

fn require_type<'a>(
    catalog: &'a EntryTypeCatalog,
    entry_type: &EntryTypeName,
) -> Result<&'a EntryType, StoreError> {
    catalog.get(entry_type.as_str()).ok_or_else(|| {
        let offered: Vec<&str> = catalog
            .types()
            .iter()
            .map(|definition| definition.name.as_str())
            .collect();
        StoreError::InvalidInput(format!(
            "unknown entry type `{entry_type}`; available: {}",
            offered.join(", ")
        ))
    })
}

fn dedup_normalized_aliases(aliases: Vec<String>) -> Vec<String> {
    let unique: BTreeSet<String> = aliases
        .into_iter()
        .filter(|alias| !alias.is_empty())
        .collect();
    unique.into_iter().collect()
}

fn match_values_from_json(value: &JsonValue) -> Vec<String> {
    match value {
        JsonValue::String(text) => vec![text.clone()],
        JsonValue::Number(number) => vec![number.to_string()],
        JsonValue::Array(items) => items.iter().flat_map(match_values_from_json).collect(),
        _ => Vec::new(),
    }
}

fn alpha_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn rewrite_entry_id_links(body: &str, source_id: &EntryId, target_id: &EntryId) -> String {
    rewrite_links(body, |written| {
        (EntryId::new(written).ok().as_ref() == Some(source_id))
            .then(|| target_id.as_str().to_owned())
    })
}

pub(crate) fn truncate_to_seconds(time: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp(time.timestamp(), 0).unwrap_or(time)
}

pub(crate) fn optional_text(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::Text(text.to_owned()),
        None => Value::Null,
    }
}

async fn execute_sql_script(connection: &Connection, script: &str) -> Result<(), StoreError> {
    let without_comments: String = script
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    for raw_statement in without_comments.split(';') {
        let statement = raw_statement.trim();
        if !statement.is_empty() {
            connection.execute(statement, ()).await?;
        }
    }
    Ok(())
}
