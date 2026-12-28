-- 0001_memory_v2.sql
-- Canonical Turso SQLite schema for Mnemosyne v2 (Personal World Model).

-- 1. Entities & Knowledge Notes (Graph Nodes)
CREATE TABLE IF NOT EXISTS entries (
    entry_id TEXT PRIMARY KEY,          -- ent_<26-char-ulid> for all entries (immutable)
    slug TEXT UNIQUE,                   -- optional human-readable slug (e.g. 'people/aram-petrosyan')
    entry_type TEXT NOT NULL,           -- references config entry_types (e.g. person, organization, decision)
    is_entity INTEGER NOT NULL DEFAULT 0, -- 1 = identifiable entity, 0 = knowledge note
    title TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active', -- 'active' | 'contested' | 'stale' | 'archived'
    sensitive INTEGER NOT NULL DEFAULT 0,
    attribution TEXT NOT NULL,          -- 'stated-by-owner' | 'stated-by-other' | 'ai-inferred'
    author TEXT,
    stale_after TEXT,                   -- YYYY-MM-DD
    fields_json TEXT NOT NULL DEFAULT '{}', -- arbitrary key-value JSON (replaces custom YAML frontmatter)
    sources_json TEXT NOT NULL DEFAULT '[]',
    body TEXT NOT NULL DEFAULT '',      -- Markdown prose with [[ent_<ulid>|Label]] wikilinks
    token_count INTEGER NOT NULL DEFAULT 0,
    merged_into TEXT,                   -- target entry_id if archived via merge
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_entries_type_status ON entries (entry_type, status);
CREATE INDEX IF NOT EXISTS idx_entries_entity ON entries (is_entity, status);

-- 2. Entity Deduplication & Alias Lookup
CREATE TABLE IF NOT EXISTS entity_aliases (
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    alias_normalized TEXT NOT NULL,     -- lowercased, trimmed
    alias_kind TEXT NOT NULL,           -- 'title' | 'alias' | 'match_field'
    PRIMARY KEY (entry_id, alias_normalized, alias_kind)
);
CREATE INDEX IF NOT EXISTS idx_entity_aliases_lookup ON entity_aliases (alias_normalized);

-- 3. Auto-Versioned Temporal Field History (phone, address, role, etc.)
CREATE TABLE IF NOT EXISTS entity_field_history (
    history_id INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    field_name TEXT NOT NULL,
    value_json TEXT NOT NULL,
    valid_from TEXT,                    -- YYYY-MM-DD
    valid_to TEXT,                      -- NULL = current value
    source TEXT,
    recorded_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_entity_field_history ON entity_field_history (entry_id, field_name, valid_to);

-- 4. Graph Edges (Wikilinks + Explicit Entry Relations)
CREATE TABLE IF NOT EXISTS entry_links (
    source_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    target_id TEXT NOT NULL,            -- entry_id (or unresolved raw target)
    label TEXT,
    link_kind TEXT NOT NULL DEFAULT 'wikilink', -- 'wikilink' | 'field_ref' | 'contested_by'
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, target_id, link_kind, position)
);
CREATE INDEX IF NOT EXISTS idx_entry_links_target ON entry_links (target_id);

-- 5. Hybrid Search (BM25 + Dense Vectors)
CREATE TABLE IF NOT EXISTS entry_terms (
    term TEXT NOT NULL,
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    weighted_frequency REAL NOT NULL,
    PRIMARY KEY (term, entry_id)
);

CREATE TABLE IF NOT EXISTS entry_embeddings (
    entry_id TEXT PRIMARY KEY REFERENCES entries(entry_id) ON DELETE CASCADE,
    dimensions INTEGER NOT NULL,
    vector_le BLOB NOT NULL
);

-- 6. Relational Tables Catalog & Cross-Reference Index
CREATE TABLE IF NOT EXISTS table_schemas (
    table_slug TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    sensitive INTEGER NOT NULL DEFAULT 0,
    review_policy TEXT NOT NULL DEFAULT 'pending_review', -- 'auto_apply' | 'pending_review'
    schema_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',                -- 'active' | 'archived'
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Reverse index of every EntityRef / RowRef cell across all tbl_<slug> tables.
CREATE TABLE IF NOT EXISTS table_refs (
    source_table TEXT NOT NULL,
    source_row_id TEXT NOT NULL,
    source_column TEXT NOT NULL,
    target_kind TEXT NOT NULL,          -- 'entity' | 'row'
    target_id TEXT NOT NULL,            -- entry_id or row_id
    target_table TEXT,                  -- set when target_kind = 'row'
    source_status TEXT NOT NULL DEFAULT 'active',
    PRIMARY KEY (source_table, source_row_id, source_column, target_id)
);
CREATE INDEX IF NOT EXISTS idx_table_refs_target ON table_refs (target_kind, target_id, source_status);

-- 7. Capture ChangeSets & Atomic Undo Log
CREATE TABLE IF NOT EXISTS changesets (
    changeset_id TEXT PRIMARY KEY,      -- chg_<ulid>
    status TEXT NOT NULL,               -- 'needs_clarification' | 'pending_review' | 'applied' | 'reverted' | 'rejected'
    source_kind TEXT NOT NULL,
    source_reference TEXT NOT NULL,
    raw_archive_hash TEXT NOT NULL,
    summary TEXT NOT NULL,
    changeset_json TEXT NOT NULL,       -- full ChangeSet (operations + clarifications)
    undo_log_json TEXT,                 -- inverse snapshots recorded atomically on apply (for 1-call revert)
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_changesets_status ON changesets (status, created_at DESC);

-- 8. Unified Triggers & Attention
CREATE TABLE IF NOT EXISTS triggers (
    trigger_id TEXT PRIMARY KEY,        -- trg_<ulid>
    title TEXT NOT NULL,
    body TEXT,
    condition_kind TEXT NOT NULL,       -- 'once' | 'cron' | 'deadline' | 'data_date_relative' | 'data_threshold' | 'drift' | 'context'
    delivery_mode TEXT NOT NULL,        -- 'push' | 'digest' | 'pull_only'
    state TEXT NOT NULL,                -- 'armed' | 'fired' | 'snoozed' | 'done' | 'dismissed'
    trigger_json TEXT NOT NULL,
    next_eval_at TEXT,
    source_table TEXT,                  -- indexed for reactive DataDateRelative re-eval
    source_row_id TEXT,
    context_entity_id TEXT,             -- indexed for instant Briefing queries
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_triggers_eval ON triggers (state, next_eval_at);
CREATE INDEX IF NOT EXISTS idx_triggers_row ON triggers (source_table, source_row_id, state);
CREATE INDEX IF NOT EXISTS idx_triggers_context ON triggers (context_entity_id, state);

CREATE TABLE IF NOT EXISTS attention_events (
    event_id TEXT PRIMARY KEY,
    trigger_id TEXT NOT NULL REFERENCES triggers(trigger_id) ON DELETE CASCADE,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attention_events_created ON attention_events (created_at DESC);

CREATE TABLE IF NOT EXISTS delivery_attempts (
    attempt_id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL REFERENCES attention_events(event_id) ON DELETE CASCADE,
    channel_name TEXT NOT NULL,
    status TEXT NOT NULL,               -- 'sent' | 'failed' | 'abandoned'
    error_message TEXT,
    attempted_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS owner_preference (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    preference_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- 9. Background Capture Jobs
CREATE TABLE IF NOT EXISTS capture_jobs (
    job_id TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    job_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_capture_jobs_queue ON capture_jobs (state, created_at);
CREATE INDEX IF NOT EXISTS idx_capture_jobs_created ON capture_jobs (created_at);
