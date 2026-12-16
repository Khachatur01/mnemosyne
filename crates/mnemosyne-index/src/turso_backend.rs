use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::NaiveDate;
use mnemosyne_core::{LifecycleStatus, SpaceId};
use mnemosyne_okf::{Document, extract_links};
use mnemosyne_store::{EntryPath, SpaceRepository};
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::IndexError;
use crate::model::{
    BoxFuture, GraphEntry, GraphLink, IncomingLink, IndexStorage, LinkNeighborhood, SearchHit,
    SearchQuery, SpaceGraph, SpaceWatermark, TextEmbedder,
};
use crate::ranking::{
    bm25_term_score, combine_hybrid_score, cosine_similarity, decode_vector_le, encode_vector_le,
};
use crate::tokenizer::{build_snippet, normalize_link_target, tokenize, weighted_term_frequencies};

const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        include_str!("../../../migrations/0001_initial_index.sql"),
    ),
    (
        11,
        include_str!("../../../migrations/0011_merged_into_index.sql"),
    ),
];

/// The frontmatter field an archived, merged proposal names its target in.
const MERGED_INTO_KEY: &str = "merged_into";

const SNIPPET_MAX_CHARS: usize = 180;

/// Turso-backed implementation of [`IndexStorage`].
pub struct TursoIndex {
    database: Database,
    connection: Mutex<Connection>,
}

impl TursoIndex {
    pub async fn open(path: &Path) -> Result<Self, IndexError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(mnemosyne_store::StoreError::Io)?;
        }
        let path_text = path.to_string_lossy().into_owned();
        let database = Builder::new_local(&path_text).build().await?;
        let connection = database.connect()?;
        Ok(Self {
            database,
            connection: Mutex::new(connection),
        })
    }

    pub async fn open_in_memory() -> Result<Self, IndexError> {
        let database = Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        Ok(Self {
            database,
            connection: Mutex::new(connection),
        })
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    async fn migrate_inner(&self) -> Result<(), IndexError> {
        let connection = self.connection.lock().await;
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

            execute_sql_script(&connection, sql).await?;
            let now = chrono::Utc::now().to_rfc3339();
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [Value::Integer(version), Value::Text(now)],
                )
                .await?;
        }
        Ok(())
    }

    async fn upsert_entry_locked(
        connection: &Connection,
        space_id: &SpaceId,
        path: &EntryPath,
        document: &Document,
        embedding: Option<&[f32]>,
    ) -> Result<(), IndexError> {
        Self::delete_entry_locked(connection, space_id, path).await?;

        let frontmatter = &document.frontmatter;
        let status = frontmatter
            .status
            .as_deref()
            .unwrap_or_else(|| LifecycleStatus::Active.as_str());
        let stale_after = frontmatter.stale_after.map(|date| date.to_string());
        let sources_json = serde_json::to_string(&frontmatter.sources)?;
        let merged_into = frontmatter
            .extra
            .get(MERGED_INTO_KEY)
            .and_then(|value| value.as_str());

        let (token_count, term_frequencies) = weighted_term_frequencies(
            frontmatter.title.as_deref(),
            &frontmatter.entry_type,
            &document.body,
        );

        connection
            .execute(
                "INSERT INTO entries (
                    space_id, entry_path, entry_type, title, status,
                    stale_after, author, sources_json, body, token_count, merged_into
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                [
                    Value::Text(space_id.as_str().to_owned()),
                    Value::Text(path.as_str().to_owned()),
                    Value::Text(frontmatter.entry_type.clone()),
                    optional_text(frontmatter.title.as_deref()),
                    Value::Text(status.to_owned()),
                    optional_text(stale_after.as_deref()),
                    optional_text(frontmatter.author.as_deref()),
                    Value::Text(sources_json),
                    Value::Text(document.body.clone()),
                    Value::Integer(token_count as i64),
                    optional_text(merged_into),
                ],
            )
            .await?;

        for (term, weighted_frequency) in term_frequencies {
            connection
                .execute(
                    "INSERT INTO entry_terms (space_id, term, entry_path, weighted_frequency)
                     VALUES (?1, ?2, ?3, ?4)",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(term),
                        Value::Text(path.as_str().to_owned()),
                        Value::Real(weighted_frequency),
                    ],
                )
                .await?;
        }

        for (position, raw_target) in extract_links(&document.body).into_iter().enumerate() {
            let normalized = normalize_link_target(&raw_target);
            connection
                .execute(
                    "INSERT INTO entry_links (
                        space_id, source_path, raw_target, normalized_target, position
                    ) VALUES (?1, ?2, ?3, ?4, ?5)",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(path.as_str().to_owned()),
                        Value::Text(raw_target),
                        Value::Text(normalized),
                        Value::Integer(position as i64),
                    ],
                )
                .await?;
        }

        if let Some(vector) = embedding
            && !vector.is_empty()
        {
            connection
                .execute(
                    "INSERT INTO entry_embeddings (space_id, entry_path, dimensions, vector_le)
                     VALUES (?1, ?2, ?3, ?4)",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(path.as_str().to_owned()),
                        Value::Integer(vector.len() as i64),
                        Value::Blob(encode_vector_le(vector)),
                    ],
                )
                .await?;
        }

        Ok(())
    }

    async fn delete_entry_locked(
        connection: &Connection,
        space_id: &SpaceId,
        path: &EntryPath,
    ) -> Result<(), IndexError> {
        let params = || {
            [
                Value::Text(space_id.as_str().to_owned()),
                Value::Text(path.as_str().to_owned()),
            ]
        };
        connection
            .execute(
                "DELETE FROM entry_terms WHERE space_id = ?1 AND entry_path = ?2",
                params(),
            )
            .await?;
        connection
            .execute(
                "DELETE FROM entry_links WHERE space_id = ?1 AND source_path = ?2",
                params(),
            )
            .await?;
        connection
            .execute(
                "DELETE FROM entry_embeddings WHERE space_id = ?1 AND entry_path = ?2",
                params(),
            )
            .await?;
        connection
            .execute(
                "DELETE FROM entries WHERE space_id = ?1 AND entry_path = ?2",
                params(),
            )
            .await?;
        Ok(())
    }

    async fn purge_space_locked(
        connection: &Connection,
        space_id: &SpaceId,
    ) -> Result<(), IndexError> {
        let param = || [Value::Text(space_id.as_str().to_owned())];
        connection
            .execute("DELETE FROM entry_terms WHERE space_id = ?1", param())
            .await?;
        connection
            .execute("DELETE FROM entry_links WHERE space_id = ?1", param())
            .await?;
        connection
            .execute("DELETE FROM entry_embeddings WHERE space_id = ?1", param())
            .await?;
        connection
            .execute("DELETE FROM entries WHERE space_id = ?1", param())
            .await?;
        connection
            .execute("DELETE FROM space_watermarks WHERE space_id = ?1", param())
            .await?;
        Ok(())
    }

    async fn search_inner(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, IndexError> {
        if query.allowed_spaces.is_empty() || query.limit == 0 {
            return Ok(Vec::new());
        }

        let unique_spaces: BTreeSet<SpaceId> = query.allowed_spaces.iter().cloned().collect();
        let query_terms: BTreeSet<String> = tokenize(&query.text).into_iter().collect();
        let has_lexical_terms = !query_terms.is_empty();
        fn usable(vector: &Option<Vec<f32>>) -> Option<&[f32]> {
            vector.as_deref().filter(|vector| !vector.is_empty())
        }
        let query_vector = usable(&query.query_embedding);
        let private_query_vector = usable(&query.private_query_embedding);
        let has_query_vector = query_vector.is_some() || private_query_vector.is_some();

        let connection = self.connection.lock().await;

        let mut total_docs = 0usize;
        let mut total_tokens = 0usize;
        for space_id in &unique_spaces {
            let mut rows = connection
                .query(
                    "SELECT COUNT(*), COALESCE(SUM(token_count), 0)
                     FROM entries WHERE space_id = ?1",
                    [Value::Text(space_id.as_str().to_owned())],
                )
                .await?;
            if let Some(row) = rows.next().await? {
                let count: i64 = row.get(0)?;
                let sum_tokens: i64 = row.get(1)?;
                total_docs += count.max(0) as usize;
                total_tokens += sum_tokens.max(0) as usize;
            }
        }

        if total_docs == 0 {
            return Ok(Vec::new());
        }
        let average_doc_tokens = (total_tokens as f64 / total_docs as f64).max(1.0);

        // Term -> Vec<(SpaceId, path_str, weighted_frequency)>
        let mut postings_by_term: BTreeMap<String, Vec<(SpaceId, String, f64)>> = BTreeMap::new();
        for term in &query_terms {
            let mut postings = Vec::new();
            for space_id in &unique_spaces {
                let mut rows = connection
                    .query(
                        "SELECT entry_path, weighted_frequency
                         FROM entry_terms WHERE space_id = ?1 AND term = ?2",
                        [
                            Value::Text(space_id.as_str().to_owned()),
                            Value::Text(term.clone()),
                        ],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let path_text: String = row.get(0)?;
                    let frequency: f64 = row.get(1)?;
                    postings.push((space_id.clone(), path_text, frequency));
                }
            }
            postings_by_term.insert(term.clone(), postings);
        }

        let mut vector_scores: BTreeMap<(SpaceId, String), f64> = BTreeMap::new();
        for space_id in &unique_spaces {
            // Vectors of a private space come from the private model.
            let space_vector = if query.private_spaces.contains(space_id) {
                &private_query_vector
            } else {
                &query_vector
            };
            if let Some(target_vector) = *space_vector {
                let mut rows = connection
                    .query(
                        "SELECT entry_path, vector_le
                         FROM entry_embeddings WHERE space_id = ?1",
                        [Value::Text(space_id.as_str().to_owned())],
                    )
                    .await?;
                while let Some(row) = rows.next().await? {
                    let path_text: String = row.get(0)?;
                    let raw_blob: Vec<u8> = row.get(1)?;
                    let stored_vector = decode_vector_le(&raw_blob)?;
                    if let Some(similarity) = cosine_similarity(target_vector, &stored_vector)
                        && similarity > 0.0
                    {
                        vector_scores.insert((space_id.clone(), path_text), similarity);
                    }
                }
            }
        }

        // Load entry metadata across allowed spaces and score eligible candidates.
        let mut stored_entries: BTreeMap<(SpaceId, String), StoredEntryRow> = BTreeMap::new();
        for space_id in &unique_spaces {
            let mut rows = connection
                .query(
                    "SELECT entry_path, entry_type, title, status, stale_after, body, token_count
                     FROM entries WHERE space_id = ?1",
                    [Value::Text(space_id.as_str().to_owned())],
                )
                .await?;
            while let Some(row) = rows.next().await? {
                let path_text: String = row.get(0)?;
                let entry_type: String = row.get(1)?;
                let title: Option<String> = row.get(2)?;
                let status: String = row.get(3)?;
                let stale_after_raw: Option<String> = row.get(4)?;
                let body: String = row.get(5)?;
                let token_count: i64 = row.get(6)?;
                let stale_after = stale_after_raw
                    .as_deref()
                    .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok());

                stored_entries.insert(
                    (space_id.clone(), path_text),
                    StoredEntryRow {
                        entry_type,
                        title,
                        status,
                        stale_after,
                        body,
                        token_count: token_count.max(1) as usize,
                    },
                );
            }
        }

        let mut raw_bm25_scores: BTreeMap<(SpaceId, String), f64> = BTreeMap::new();
        for postings in postings_by_term.values() {
            let matching_docs = postings.len();
            for (space_id, path_text, weighted_frequency) in postings {
                let key = (space_id.clone(), path_text.clone());
                if let Some(entry_row) = stored_entries.get(&key) {
                    let contribution = bm25_term_score(
                        *weighted_frequency,
                        entry_row.token_count,
                        average_doc_tokens,
                        total_docs,
                        matching_docs,
                    );
                    *raw_bm25_scores.entry(key).or_insert(0.0) += contribution;
                }
            }
        }

        let mut hits = Vec::new();
        for ((space_id, path_text), entry_row) in stored_entries {
            if entry_row.status == "inbox" && !query.include_inbox {
                continue;
            }
            if entry_row.status == "archived" && !query.include_archived {
                continue;
            }
            if !query.entry_types.is_empty()
                && !query
                    .entry_types
                    .iter()
                    .any(|allowed_type| allowed_type == &entry_row.entry_type)
            {
                continue;
            }

            let key = (space_id, path_text);
            let raw_bm25 = raw_bm25_scores.get(&key).copied().unwrap_or(0.0);
            let vector_similarity = vector_scores.get(&key).copied();

            let matched = match (has_lexical_terms, has_query_vector) {
                (true, false) => raw_bm25 > 0.0,
                (false, true) => vector_similarity.unwrap_or(0.0) > 0.0,
                (true, true) => raw_bm25 > 0.0 || vector_similarity.unwrap_or(0.0) > 0.0,
                (false, false) => true,
            };
            if !matched {
                continue;
            }

            let (space_id, path_text) = key;
            let entry_path = EntryPath::new(&path_text)?;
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
                space_id,
                path: entry_path,
                entry_type: entry_row.entry_type,
                title: entry_row.title,
                status: entry_row.status,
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
                .then_with(|| left.space_id.cmp(&right.space_id))
                .then_with(|| left.path.cmp(&right.path))
        });
        hits.truncate(query.limit);
        Ok(hits)
    }
}

struct StoredEntryRow {
    entry_type: String,
    title: Option<String>,
    status: String,
    stale_after: Option<NaiveDate>,
    body: String,
    token_count: usize,
}

fn optional_text(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::Text(text.to_owned()),
        None => Value::Null,
    }
}

fn embedding_input_for_document(document: &Document) -> String {
    match document.frontmatter.title.as_deref() {
        Some(title) => format!("{title}\n\n{}", document.body),
        None => document.body.clone(),
    }
}

async fn execute_sql_script(connection: &Connection, script: &str) -> Result<(), IndexError> {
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

impl IndexStorage for TursoIndex {
    fn migrate(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.migrate_inner().await })
    }

    fn index_entry<'a>(
        &'a self,
        space_id: &'a SpaceId,
        path: &'a EntryPath,
        document: &'a Document,
        embedding: Option<&'a [f32]>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection.execute("BEGIN", ()).await?;
            match Self::upsert_entry_locked(&connection, space_id, path, document, embedding).await
            {
                Ok(()) => {
                    connection.execute("COMMIT", ()).await?;
                    Ok(())
                }
                Err(error) => {
                    let _ = connection.execute("ROLLBACK", ()).await;
                    Err(error)
                }
            }
        })
    }

    fn remove_entry<'a>(&'a self, space_id: &'a SpaceId, path: &'a EntryPath) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection.execute("BEGIN", ()).await?;
            match Self::delete_entry_locked(&connection, space_id, path).await {
                Ok(()) => {
                    connection.execute("COMMIT", ()).await?;
                    Ok(())
                }
                Err(error) => {
                    let _ = connection.execute("ROLLBACK", ()).await;
                    Err(error)
                }
            }
        })
    }

    fn purge_space<'a>(&'a self, space_id: &'a SpaceId) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection.execute("BEGIN", ()).await?;
            match Self::purge_space_locked(&connection, space_id).await {
                Ok(()) => {
                    connection.execute("COMMIT", ()).await?;
                    Ok(())
                }
                Err(error) => {
                    let _ = connection.execute("ROLLBACK", ()).await;
                    Err(error)
                }
            }
        })
    }

    fn rebuild_space<'a>(
        &'a self,
        space_id: &'a SpaceId,
        repository: &'a SpaceRepository,
        embedder: Option<&'a dyn TextEmbedder>,
    ) -> BoxFuture<'a, SpaceWatermark> {
        Box::pin(async move {
            let entries = repository.read_all_entries()?;
            let head_revision = repository.head_revision()?;

            // Precompute embeddings before taking the database lock.
            let mut prepared = Vec::with_capacity(entries.len());
            for (entry_path, document) in entries {
                let vector = match embedder {
                    Some(provider) => {
                        let input = embedding_input_for_document(&document);
                        Some(provider.embed(&input).await?)
                    }
                    None => None,
                };
                prepared.push((entry_path, document, vector));
            }

            let entry_count = prepared.len();
            let connection = self.connection.lock().await;
            connection.execute("BEGIN", ()).await?;

            let outcome = async {
                Self::purge_space_locked(&connection, space_id).await?;
                for (entry_path, document, vector) in &prepared {
                    Self::upsert_entry_locked(
                        &connection,
                        space_id,
                        entry_path,
                        document,
                        vector.as_deref(),
                    )
                    .await?;
                }
                connection
                    .execute(
                        "INSERT INTO space_watermarks (space_id, head_revision, entry_count)
                         VALUES (?1, ?2, ?3)",
                        [
                            Value::Text(space_id.as_str().to_owned()),
                            Value::Text(head_revision.clone()),
                            Value::Integer(entry_count as i64),
                        ],
                    )
                    .await?;
                Ok::<(), IndexError>(())
            }
            .await;

            match outcome {
                Ok(()) => {
                    connection.execute("COMMIT", ()).await?;
                    Ok(SpaceWatermark {
                        space_id: space_id.clone(),
                        head_revision,
                        entry_count,
                    })
                }
                Err(error) => {
                    let _ = connection.execute("ROLLBACK", ()).await;
                    Err(error)
                }
            }
        })
    }

    fn watermark<'a>(&'a self, space_id: &'a SpaceId) -> BoxFuture<'a, Option<SpaceWatermark>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT head_revision, entry_count
                     FROM space_watermarks WHERE space_id = ?1",
                    [Value::Text(space_id.as_str().to_owned())],
                )
                .await?;
            let Some(row) = rows.next().await? else {
                return Ok(None);
            };
            let head_revision: String = row.get(0)?;
            let entry_count: i64 = row.get(1)?;
            Ok(Some(SpaceWatermark {
                space_id: space_id.clone(),
                head_revision,
                entry_count: entry_count.max(0) as usize,
            }))
        })
    }

    fn search<'a>(&'a self, query: &'a SearchQuery) -> BoxFuture<'a, Vec<SearchHit>> {
        Box::pin(async move { self.search_inner(query).await })
    }

    fn outgoing_links<'a>(
        &'a self,
        space_id: &'a SpaceId,
        path: &'a EntryPath,
    ) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT normalized_target
                     FROM entry_links
                     WHERE space_id = ?1 AND source_path = ?2
                     ORDER BY position ASC",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(path.as_str().to_owned()),
                    ],
                )
                .await?;
            let mut targets = Vec::new();
            while let Some(row) = rows.next().await? {
                targets.push(row.get::<String>(0)?);
            }
            Ok(targets)
        })
    }

    fn backlinks<'a>(
        &'a self,
        space_id: &'a SpaceId,
        target: &'a str,
    ) -> BoxFuture<'a, Vec<EntryPath>> {
        Box::pin(async move {
            let normalized = normalize_link_target(target);
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT DISTINCT source_path
                     FROM entry_links
                     WHERE space_id = ?1 AND normalized_target = ?2
                     ORDER BY source_path ASC",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(normalized),
                    ],
                )
                .await?;
            let mut sources = Vec::new();
            while let Some(row) = rows.next().await? {
                let raw_source: String = row.get(0)?;
                sources.push(EntryPath::new(&raw_source)?);
            }
            Ok(sources)
        })
    }

    fn neighborhood<'a>(
        &'a self,
        space_id: &'a SpaceId,
        path: &'a EntryPath,
    ) -> BoxFuture<'a, LinkNeighborhood> {
        Box::pin(async move {
            let outgoing_targets = self.outgoing_links(space_id, path).await?;
            let backlink_sources = self.backlinks(space_id, path.as_str()).await?;
            let incoming = self.links_to(space_id, path).await?;
            Ok(LinkNeighborhood {
                outgoing_targets,
                backlink_sources,
                incoming,
            })
        })
    }

    fn links_to<'a>(
        &'a self,
        space_id: &'a SpaceId,
        path: &'a EntryPath,
    ) -> BoxFuture<'a, Vec<IncomingLink>> {
        Box::pin(async move {
            let relative = normalize_link_target(path.as_str());
            let full = format!("{space_id}/{relative}");
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT DISTINCT space_id, source_path, normalized_target
                     FROM entry_links
                     WHERE (space_id = ?1 AND normalized_target IN (?2, ?3))
                        OR (space_id != ?1 AND normalized_target = ?3)
                     ORDER BY space_id, source_path",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(relative),
                        Value::Text(full),
                    ],
                )
                .await?;
            let mut links = Vec::new();
            while let Some(row) = rows.next().await? {
                links.push(IncomingLink {
                    space_id: SpaceId::new(&row.get::<String>(0)?)?,
                    source: EntryPath::new(&row.get::<String>(1)?)?,
                    target: row.get(2)?,
                });
            }
            Ok(links)
        })
    }

    fn graph<'a>(&'a self, space_id: &'a SpaceId) -> BoxFuture<'a, SpaceGraph> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let space = Value::Text(space_id.as_str().to_owned());
            let mut rows = connection
                .query(
                    "SELECT entry_path, entry_type, title, status, merged_into
                     FROM entries WHERE space_id = ?1 ORDER BY entry_path",
                    [space.clone()],
                )
                .await?;
            let mut entries = Vec::new();
            while let Some(row) = rows.next().await? {
                entries.push(GraphEntry {
                    path: EntryPath::new(&row.get::<String>(0)?)?,
                    entry_type: row.get(1)?,
                    title: row.get(2)?,
                    status: row.get(3)?,
                    merged_into: row.get(4)?,
                });
            }
            let mut rows = connection
                .query(
                    "SELECT DISTINCT source_path, normalized_target
                     FROM entry_links WHERE space_id = ?1
                     ORDER BY source_path, normalized_target",
                    [space],
                )
                .await?;
            let mut links = Vec::new();
            while let Some(row) = rows.next().await? {
                links.push(GraphLink {
                    source: EntryPath::new(&row.get::<String>(0)?)?,
                    target: row.get(1)?,
                });
            }
            Ok(SpaceGraph { entries, links })
        })
    }
}
