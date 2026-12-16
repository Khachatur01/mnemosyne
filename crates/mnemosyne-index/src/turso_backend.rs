use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;

use chrono::NaiveDate;
use mnemosyne_core::LifecycleStatus;
use mnemosyne_okf::{Document, extract_links};
use mnemosyne_store::{EntryPath, Vault};
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::IndexError;
use crate::model::{
    BoxFuture, GraphEntry, GraphLink, IncomingLink, IndexStorage, LinkNeighborhood, SearchHit,
    SearchQuery, TextEmbedder, VaultGraph, Watermark,
};
use crate::ranking::{
    bm25_term_score, combine_hybrid_score, cosine_similarity, decode_vector_le, encode_vector_le,
};
use crate::tokenizer::{build_snippet, normalize_link_target, tokenize, weighted_term_frequencies};

/// Versions 1 and 11 indexed several spaces; 12 replaces them.
const MIGRATIONS: &[(i64, &str)] = &[(
    12,
    include_str!("../../../migrations/0012_single_vault_index.sql"),
)];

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
        path: &EntryPath,
        document: &Document,
        embedding: Option<&[f32]>,
    ) -> Result<(), IndexError> {
        Self::delete_entry_locked(connection, path).await?;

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
                    entry_path, entry_type, title, status,
                    stale_after, author, sources_json, body, token_count, merged_into
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                [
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
                    "INSERT INTO entry_terms (term, entry_path, weighted_frequency)
                     VALUES (?1, ?2, ?3)",
                    [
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
                        source_path, raw_target, normalized_target, position
                    ) VALUES (?1, ?2, ?3, ?4)",
                    [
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
                    "INSERT INTO entry_embeddings (entry_path, dimensions, vector_le)
                     VALUES (?1, ?2, ?3)",
                    [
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
        path: &EntryPath,
    ) -> Result<(), IndexError> {
        let params = || [Value::Text(path.as_str().to_owned())];
        connection
            .execute("DELETE FROM entry_terms WHERE entry_path = ?1", params())
            .await?;
        connection
            .execute("DELETE FROM entry_links WHERE source_path = ?1", params())
            .await?;
        connection
            .execute(
                "DELETE FROM entry_embeddings WHERE entry_path = ?1",
                params(),
            )
            .await?;
        connection
            .execute("DELETE FROM entries WHERE entry_path = ?1", params())
            .await?;
        Ok(())
    }

    async fn purge_locked(connection: &Connection) -> Result<(), IndexError> {
        for table in [
            "entry_terms",
            "entry_links",
            "entry_embeddings",
            "entries",
            "vault_watermark",
        ] {
            connection
                .execute(&format!("DELETE FROM {table}"), ())
                .await?;
        }
        Ok(())
    }

    async fn search_inner(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, IndexError> {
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
        if total_docs == 0 {
            return Ok(Vec::new());
        }
        let average_doc_tokens = (total_tokens as f64 / total_docs as f64).max(1.0);

        // Term -> Vec<(path, weighted_frequency)>
        let mut postings_by_term: BTreeMap<String, Vec<(String, f64)>> = BTreeMap::new();
        for term in &query_terms {
            let mut rows = connection
                .query(
                    "SELECT entry_path, weighted_frequency FROM entry_terms WHERE term = ?1",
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
                .query("SELECT entry_path, vector_le FROM entry_embeddings", ())
                .await?;
            while let Some(row) = rows.next().await? {
                let path_text: String = row.get(0)?;
                let raw_blob: Vec<u8> = row.get(1)?;
                let stored_vector = decode_vector_le(&raw_blob)?;
                if let Some(similarity) = cosine_similarity(target_vector, &stored_vector)
                    && similarity > 0.0
                {
                    vector_scores.insert(path_text, similarity);
                }
            }
        }

        let mut stored_entries: BTreeMap<String, StoredEntryRow> = BTreeMap::new();
        let mut rows = connection
            .query(
                "SELECT entry_path, entry_type, title, status, stale_after, body, token_count
                 FROM entries",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let path_text: String = row.get(0)?;
            let stale_after_raw: Option<String> = row.get(4)?;
            let token_count: i64 = row.get(6)?;
            stored_entries.insert(
                path_text,
                StoredEntryRow {
                    entry_type: row.get(1)?,
                    title: row.get(2)?,
                    status: row.get(3)?,
                    stale_after: stale_after_raw
                        .as_deref()
                        .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()),
                    body: row.get(5)?,
                    token_count: token_count.max(1) as usize,
                },
            );
        }

        let mut raw_bm25_scores: BTreeMap<String, f64> = BTreeMap::new();
        for postings in postings_by_term.values() {
            let matching_docs = postings.len();
            for (path_text, weighted_frequency) in postings {
                if let Some(entry_row) = stored_entries.get(path_text) {
                    let contribution = bm25_term_score(
                        *weighted_frequency,
                        entry_row.token_count,
                        average_doc_tokens,
                        total_docs,
                        matching_docs,
                    );
                    *raw_bm25_scores.entry(path_text.clone()).or_insert(0.0) += contribution;
                }
            }
        }

        let mut hits = Vec::new();
        for (path_text, entry_row) in stored_entries {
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

            let raw_bm25 = raw_bm25_scores.get(&path_text).copied().unwrap_or(0.0);
            let vector_similarity = vector_scores.get(&path_text).copied();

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
                path: EntryPath::new(&path_text)?,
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
                .then_with(|| left.path.cmp(&right.path))
        });
        hits.truncate(query.limit);
        Ok(hits)
    }

    /// Runs `work` in one transaction, rolling back when it fails.
    async fn in_transaction<T>(
        connection: &Connection,
        work: impl Future<Output = Result<T, IndexError>>,
    ) -> Result<T, IndexError> {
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
        path: &'a EntryPath,
        document: &'a Document,
        embedding: Option<&'a [f32]>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::in_transaction(
                &connection,
                Self::upsert_entry_locked(&connection, path, document, embedding),
            )
            .await
        })
    }

    fn remove_entry<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::in_transaction(&connection, Self::delete_entry_locked(&connection, path)).await
        })
    }

    fn rebuild<'a>(
        &'a self,
        vault: &'a Vault,
        embedder: Option<&'a dyn TextEmbedder>,
    ) -> BoxFuture<'a, Watermark> {
        Box::pin(async move {
            let entries = vault.read_all_entries()?;
            let head_revision = vault.head_revision()?;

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

            let watermark = Watermark {
                head_revision,
                entry_count: prepared.len(),
            };
            let connection = self.connection.lock().await;
            Self::in_transaction(&connection, async {
                Self::purge_locked(&connection).await?;
                for (entry_path, document, vector) in &prepared {
                    Self::upsert_entry_locked(&connection, entry_path, document, vector.as_deref())
                        .await?;
                }
                connection
                    .execute(
                        "INSERT INTO vault_watermark (id, head_revision, entry_count)
                         VALUES (1, ?1, ?2)",
                        [
                            Value::Text(watermark.head_revision.clone()),
                            Value::Integer(watermark.entry_count as i64),
                        ],
                    )
                    .await?;
                Ok(())
            })
            .await?;
            Ok(watermark)
        })
    }

    fn watermark(&self) -> BoxFuture<'_, Option<Watermark>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT head_revision, entry_count FROM vault_watermark WHERE id = 1",
                    (),
                )
                .await?;
            let Some(row) = rows.next().await? else {
                return Ok(None);
            };
            let entry_count: i64 = row.get(1)?;
            Ok(Some(Watermark {
                head_revision: row.get(0)?,
                entry_count: entry_count.max(0) as usize,
            }))
        })
    }

    fn search<'a>(&'a self, query: &'a SearchQuery) -> BoxFuture<'a, Vec<SearchHit>> {
        Box::pin(async move { self.search_inner(query).await })
    }

    fn outgoing_links<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT normalized_target FROM entry_links
                     WHERE source_path = ?1 ORDER BY position ASC",
                    [Value::Text(path.as_str().to_owned())],
                )
                .await?;
            let mut targets = Vec::new();
            while let Some(row) = rows.next().await? {
                targets.push(row.get::<String>(0)?);
            }
            Ok(targets)
        })
    }

    fn backlinks<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Vec<EntryPath>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT DISTINCT source_path FROM entry_links
                     WHERE normalized_target = ?1 ORDER BY source_path ASC",
                    [Value::Text(normalize_link_target(target))],
                )
                .await?;
            let mut sources = Vec::new();
            while let Some(row) = rows.next().await? {
                sources.push(EntryPath::new(&row.get::<String>(0)?)?);
            }
            Ok(sources)
        })
    }

    fn neighborhood<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, LinkNeighborhood> {
        Box::pin(async move {
            Ok(LinkNeighborhood {
                outgoing_targets: self.outgoing_links(path).await?,
                incoming: self.links_to(path).await?,
            })
        })
    }

    fn links_to<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, Vec<IncomingLink>> {
        Box::pin(async move {
            let relative = normalize_link_target(path.as_str());
            let name = relative.rsplit('/').next().unwrap_or(&relative).to_owned();
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT DISTINCT source_path, normalized_target FROM entry_links
                     WHERE normalized_target IN (?1, ?2)
                     ORDER BY source_path",
                    [Value::Text(relative.clone()), Value::Text(name)],
                )
                .await?;
            let mut links = Vec::new();
            while let Some(row) = rows.next().await? {
                links.push(IncomingLink {
                    source: EntryPath::new(&row.get::<String>(0)?)?,
                    target: row.get(1)?,
                });
            }
            Ok(links)
        })
    }

    fn graph(&self) -> BoxFuture<'_, VaultGraph> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT entry_path, entry_type, title, status, merged_into
                     FROM entries ORDER BY entry_path",
                    (),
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
                    "SELECT DISTINCT source_path, normalized_target FROM entry_links
                     ORDER BY source_path, normalized_target",
                    (),
                )
                .await?;
            let mut links = Vec::new();
            while let Some(row) = rows.next().await? {
                links.push(GraphLink {
                    source: EntryPath::new(&row.get::<String>(0)?)?,
                    target: row.get(1)?,
                });
            }
            Ok(VaultGraph { entries, links })
        })
    }
}
