-- Rebuildable cache over the vault repository: entries, BM25 term postings,
-- wikilink graph edges, and dense vector embeddings. It replaces the index
-- of several spaces (migrations 0001 and 0011): the old tables are dropped,
-- and the vault is indexed again on the next start.

DROP TABLE IF EXISTS space_watermarks;
DROP TABLE IF EXISTS entry_embeddings;
DROP TABLE IF EXISTS entry_links;
DROP TABLE IF EXISTS entry_terms;
DROP TABLE IF EXISTS entries;

CREATE TABLE vault_watermark (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    head_revision TEXT NOT NULL,
    entry_count INTEGER NOT NULL
);

CREATE TABLE entries (
    entry_path TEXT PRIMARY KEY,
    entry_type TEXT NOT NULL,
    title TEXT,
    status TEXT NOT NULL,
    stale_after TEXT,
    author TEXT,
    sources_json TEXT NOT NULL,
    body TEXT NOT NULL,
    token_count INTEGER NOT NULL,
    -- An archived inbox proposal that was merged names the entry it went into.
    merged_into TEXT
);

CREATE INDEX idx_entries_type ON entries (entry_type);

CREATE INDEX idx_entries_status ON entries (status);

CREATE TABLE entry_terms (
    term TEXT NOT NULL,
    entry_path TEXT NOT NULL,
    weighted_frequency REAL NOT NULL,
    PRIMARY KEY (term, entry_path)
);

CREATE TABLE entry_links (
    source_path TEXT NOT NULL,
    raw_target TEXT NOT NULL,
    normalized_target TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (source_path, position)
);

CREATE INDEX idx_entry_links_backlinks ON entry_links (normalized_target);

CREATE TABLE entry_embeddings (
    entry_path TEXT PRIMARY KEY,
    dimensions INTEGER NOT NULL,
    vector_le BLOB NOT NULL
);
