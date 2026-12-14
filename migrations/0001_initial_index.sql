-- 0001_initial_index.sql
-- Rebuildable cache over OKF space repositories: entries, BM25 term postings,
-- wikilink graph edges, and dense vector embeddings.

CREATE TABLE IF NOT EXISTS space_watermarks (
    space_id TEXT PRIMARY KEY,
    head_revision TEXT NOT NULL,
    entry_count INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS entries (
    space_id TEXT NOT NULL,
    entry_path TEXT NOT NULL,
    entry_type TEXT NOT NULL,
    title TEXT,
    status TEXT NOT NULL,
    stale_after TEXT,
    author TEXT,
    sources_json TEXT NOT NULL,
    body TEXT NOT NULL,
    token_count INTEGER NOT NULL,
    PRIMARY KEY (space_id, entry_path)
);

CREATE INDEX IF NOT EXISTS idx_entries_space_type
    ON entries (space_id, entry_type);

CREATE INDEX IF NOT EXISTS idx_entries_space_status
    ON entries (space_id, status);

CREATE TABLE IF NOT EXISTS entry_terms (
    space_id TEXT NOT NULL,
    term TEXT NOT NULL,
    entry_path TEXT NOT NULL,
    weighted_frequency REAL NOT NULL,
    PRIMARY KEY (space_id, term, entry_path)
);

CREATE INDEX IF NOT EXISTS idx_entry_terms_lookup
    ON entry_terms (space_id, term);

CREATE TABLE IF NOT EXISTS entry_links (
    space_id TEXT NOT NULL,
    source_path TEXT NOT NULL,
    raw_target TEXT NOT NULL,
    normalized_target TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (space_id, source_path, position)
);

CREATE INDEX IF NOT EXISTS idx_entry_links_backlinks
    ON entry_links (space_id, normalized_target);

CREATE TABLE IF NOT EXISTS entry_embeddings (
    space_id TEXT NOT NULL,
    entry_path TEXT NOT NULL,
    dimensions INTEGER NOT NULL,
    vector_le BLOB NOT NULL,
    PRIMARY KEY (space_id, entry_path)
);
