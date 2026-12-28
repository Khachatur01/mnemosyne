# Mnemosyne v2 (Personal World Model) — Deep Implementation Plan

> **Purpose:** Self-contained engineering specification for rebuilding `ephen/memory` as a 4-pillar **Personal World Model / Cognitive Prosthetic** (Entities + Knowledge Notes + Relational Tables + Atomic `ChangeSet` Capture + Unified Triggers/Attention + Deterministic Query & Analysis + Obsidian/OKF Export).
>
> **Greenfield / Clean-Slate Mandate (approved by owner 2026-12-28):**
> - **No data migrations needed** — no valuable production data exists yet.
> - **Full refactor / rewrite and deletion of obsolete code, crates, endpoints, and SQL migrations are explicitly permitted.**
> - **No git vault:** Mnemosyne owns a single `<state-dir>` with **Turso SQLite (`memory.turso`) as the single canonical ACID store** (plus content-addressed blob folders for `attachments/` and `raw/`). `git2`, `vault/`, watermark sync, and index rebuilds are removed.
> - **OKF / Obsidian is an export/import interchange format**, not the internal storage format.
> - Legacy `inbox/` and `set_reminders` are replaced outright by atomic `ChangeSet`s and unified `Trigger`s.

---

## 0. Standing Constraints (from `AGENTS.md`)

1. **Rust 2024, resolver 3.** Descriptive names everywhere; no one-letter identifiers except tiny loop indices.
2. **Purity boundaries:** `mnemosyne-core` and `mnemosyne-tables` perform **no network or DB I/O** and contain no web/framework types.
3. **Make invalid states unrepresentable:** all REST and MCP request structs parse into checked newtypes (`mnemosyne_core::checked`) and tagged enums with `#[serde(deny_unknown_fields)]`; cross-field invariants live in `TryFrom<WireStruct>`.
4. **Untrusted model output:** fence all raw source text with a per-call random nonce; verify verbatim quotes on extracted claims; validate every LLM-proposed `ChangeOp` against live schemas and existing IDs before storing or applying.
5. **No vendor concepts outside adapters** (`mnemosyne-llm`, `mnemosyne-notify`). Messaging bots (`mnemosyne-telegram`, future WhatsApp/Viber/UI clients) remain thin external helper services consuming the REST/MCP API.
6. **Tests never call real LLM providers:** use `ScriptedChatModel`, `HashEmbedder`, and temporary `<state-dir>` paths.
7. **Validation gate after every milestone:**
   ```bash
   nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
   git diff --check
   ```

---

## 1. Target System Architecture

```mermaid
flowchart TB
  subgraph Clients["External Thin Clients (Zero Routing Logic)"]
    TG[mnemosyne-telegram / WhatsApp / Viber]
    WEB[mnemosyne-web SPA]
    CLI[mnemosyne-cli]
    MCP_C[MCP Coding Agents]
    CONN[Passive Connectors: Bank/Email/Cal/Git/IoT]
  end

  subgraph Server["mnemosyne-server (REST /v1/* + MCP /mcp)"]
    CRUD[Deterministic CRUD & Query API]
    CAP[Capture Router -> Atomic ChangeSet]
    TRIG[Unified Trigger & Attention Engine]
    ASK[Query & Analysis Planner: SQL + Graph + Search]
    EXP[Obsidian / OKF / JSON Exporter]
  end

  subgraph StateDir["Single Canonical State Directory (<state-dir>)"]
    DB[(memory.turso — Single ACID Store:\nentries + entry_links + entity_aliases + entity_field_history\n+ FTS terms + vectors + table_schemas + tbl_<slug> + table_refs\n+ changesets + triggers + attention_events)]
    CFG[(config.turso + master.key + admin.token)]
    ATTACH[(attachments/<sha256[0..2]>/<sha256>.<ext>)]
    RAW[(raw/<sha256[0..2]>/<sha256>)]
  end

  Clients --> CRUD & CAP & ASK & EXP
  CAP --> RAW & DB
  CRUD --> DB & ATTACH
  ASK --> DB
  TRIG --> DB
  TRIG -- AttentionEvent webhook --> Clients
  EXP --> DB
```

### State Directory Layout (`<state-dir>`)

```text
<state-dir>/
├── admin.token                        # Single-owner bearer token (0640)
├── master.key                         # AES-256-GCM key for sealing provider/channel secrets
├── config.turso                       # Append-only configuration revisions + sealed secrets
├── memory.turso                       # SINGLE CANONICAL ACID DATABASE (graph + tables + search + changesets + triggers)
├── attachments/<xx>/<sha256>.<ext>    # Content-addressed binary files (receipt photos, PDFs, warranties)
└── raw/<xx>/<sha256>                  # Immutable raw capture archive (text, audio, forwarded chats)
```

### Why Turso-Canonical Simplifies Everything
- **Single ACID transaction** for `commit_changeset`, `revert_changeset`, and `merge_entities` across Entities, Notes, Links, Table rows, and Triggers — zero drift, zero watermark sync, zero `git2` conflicts.
- **Flexible per-entry metadata preserved:** `entries.fields_json` holds arbitrary key-value JSON (equivalent to arbitrary OKF YAML frontmatter) without requiring a new SQL table per custom field. Dedicated `tbl_<slug>` SQL tables are created **only** for user-defined Relational Tables.
- **Real `hard_forget`:** deleting an entry/row + its `raw/` and `attachments/` blobs is a clean SQL `DELETE` + blob unlink + `VACUUM` (no git history/ODB rewrite).
- **Obsidian / OKF Export on demand:** `POST /v1/export/obsidian` / `mnemosyne-cli export` materializes `.md` files with YAML frontmatter, `[[wikilinks]]`, and rendered Markdown tables for related rows whenever needed.

### Crate Map (Keep vs. Add vs. Remove/Refactor)

| Crate | Action | Responsibility in v2 |
|---|---|---|
| `mnemosyne-core` | **Refactor** | Checked newtypes (`EntryId`, `RowId`, `TableSlug`, `ColumnName`, `AttachmentRef`, `ChangeSetId`, `TriggerId`), `EntryTypeDefinition { extractable, identifiable, tracked_fields }`, `ChangeSet` / `ChangeOp` / `ClarificationQuestion`. Remove legacy `inbox/` and `EntryPath` vault-file constraints. |
| `mnemosyne-tables` | **NEW (pure)** | Zero-I/O table schema model, column type system (`Text`, `Integer`, `Decimal`, `Money`, `Bool`, `Date`, `DateTime`, `Enum`, `EntityRef`, `RowRef`, `MultiEntityRef`, `Attachment`), row validator, and safe parameterized SQL compiler (`QuerySpec` -> SQLite/Turso SQL + bind params). |
| `mnemosyne-store` | **Rewrite (Turso)** | **Drop `git2` dependency.** Owns `MemoryStore` over `memory.turso` (Entries, Aliases, Field History, Links/Graph, BM25 FTS, Vectors, Dynamic `tbl_<slug>` Tables, `table_refs`, `ChangeSet`s + undo log, atomic `merge_entities`, `hard_forget`) plus `RawArchive` and `AttachmentStore` on disk. |
| `mnemosyne-index` | **Merge / Remove** | No separate disposable cache DB needed; BM25 tokenizer/ranking and vector cosine scoring move into `mnemosyne-store` (or stay as a pure `mnemosyne-search` helper module used directly inside `MemoryStore` transactions). |
| `mnemosyne-okf` | **Keep (Interchange)** | Pure OKF Markdown + YAML frontmatter serializer/parser + `[[wikilink]]` extractor, used for `body` wikilink parsing and Obsidian/OKF export & import. |
| `mnemosyne-config` | **Extend** | `identifiable` + `tracked_fields` on `EntryTypeDefinition`; `CapturePolicy` (`auto_apply` vs `pending_review`); `ModelRoute::SensitiveChat` (local-only, never falls back to cloud). |
| `mnemosyne-llm` | **Extend** | Schema-catalog prompt builder, `CaptureRouter` structured output schema (nonce-fenced), entity disambiguation prompt, and `QueryPlanner` / `AnalysisSynthesizer` prompts. |
| `mnemosyne-capture` | **Refactor** | `CapturePipeline`: raw archive -> secret scan -> catalog load -> LLM multi-op extraction -> deterministic server-side entity resolution & schema validation -> `ChangeSet` (`NeedsClarification` / `PendingReview` / `Applied`). |
| `mnemosyne-notify` | **Refactor** | Unified `Trigger` engine (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`), Push (`AttentionEvent` webhook + digest) vs Pull (`Briefing`), stored directly in `memory.turso`. |
| `mnemosyne-server` | **Refactor** | Clean v2 REST + MCP endpoints for Entries/Entities, Tables, Attachments, Capture/`ChangeSet`, Triggers/Briefing, Query/Ask/Analyze, and Export; keep `parity.rs` 100% green. |
| `mnemosyne-cli` | **Update** | Subcommands: `entity`, `note`, `table`, `attach`, `capture`, `changeset`, `trigger`, `brief`, `ask`, `export`. |
| `mnemosyne-web` | **Update** | Tables browser/editor, Entity Dossier view (profile + field history + notes + related table slices), Graph view, grouped `ChangeSet` review/clarification UI, Briefing view. |
| `mnemosyne-telegram` | **Simplify** | Thin external client: forward text/voice/photo to `POST /v1/capture`, render `ChangeSet` 3 states (Undo / Clarification buttons / Confirm card), and render `AttentionEvent` pushes. |

---

## 2. Consolidated Database Schema (`migrations/0001_memory_v2.sql` in `memory.turso`)

Delete all legacy `0001`–`0016` SQL files (except `config.turso`'s `0005_configuration.sql`) and start with one clean schema:

```sql
-- 1. Entities & Knowledge Notes (Graph Nodes)
CREATE TABLE entries (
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
CREATE INDEX idx_entries_type_status ON entries (entry_type, status);
CREATE INDEX idx_entries_entity ON entries (is_entity, status);

-- 2. Entity Deduplication & Alias Lookup
CREATE TABLE entity_aliases (
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    alias_normalized TEXT NOT NULL,     -- lowercased, trimmed
    alias_kind TEXT NOT NULL,           -- 'title' | 'alias' | 'match_field'
    PRIMARY KEY (entry_id, alias_normalized, alias_kind)
);
CREATE INDEX idx_entity_aliases_lookup ON entity_aliases (alias_normalized);

-- 3. Auto-Versioned Temporal Field History (phone, address, role, etc.)
CREATE TABLE entity_field_history (
    history_id INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    field_name TEXT NOT NULL,
    value_json TEXT NOT NULL,
    valid_from TEXT,                    -- YYYY-MM-DD
    valid_to TEXT,                      -- NULL = current value
    source TEXT,
    recorded_at TEXT NOT NULL
);
CREATE INDEX idx_entity_field_history ON entity_field_history (entry_id, field_name, valid_to);

-- 4. Graph Edges (Wikilinks + Explicit Entry Relations)
CREATE TABLE entry_links (
    source_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    target_id TEXT NOT NULL,            -- entry_id (or unresolved raw target)
    label TEXT,
    link_kind TEXT NOT NULL DEFAULT 'wikilink', -- 'wikilink' | 'field_ref' | 'contested_by'
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, target_id, link_kind, position)
);
CREATE INDEX idx_entry_links_target ON entry_links (target_id);

-- 5. Hybrid Search (BM25 + Dense Vectors)
CREATE TABLE entry_terms (
    term TEXT NOT NULL,
    entry_id TEXT NOT NULL REFERENCES entries(entry_id) ON DELETE CASCADE,
    weighted_frequency REAL NOT NULL,
    PRIMARY KEY (term, entry_id)
);

CREATE TABLE entry_embeddings (
    entry_id TEXT PRIMARY KEY REFERENCES entries(entry_id) ON DELETE CASCADE,
    dimensions INTEGER NOT NULL,
    vector_le BLOB NOT NULL
);

-- 6. Relational Tables Catalog & Cross-Reference Index
CREATE TABLE table_schemas (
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
CREATE TABLE table_refs (
    source_table TEXT NOT NULL,
    source_row_id TEXT NOT NULL,
    source_column TEXT NOT NULL,
    target_kind TEXT NOT NULL,          -- 'entity' | 'row'
    target_id TEXT NOT NULL,            -- entry_id or row_id
    target_table TEXT,                  -- set when target_kind = 'row'
    source_status TEXT NOT NULL DEFAULT 'active',
    PRIMARY KEY (source_table, source_row_id, source_column, target_id)
);
CREATE INDEX idx_table_refs_target ON table_refs (target_kind, target_id, source_status);

-- 7. Capture ChangeSets & Atomic Undo Log
CREATE TABLE changesets (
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
CREATE INDEX idx_changesets_status ON changesets (status, created_at DESC);

-- 8. Unified Triggers & Attention
CREATE TABLE triggers (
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
CREATE INDEX idx_triggers_eval ON triggers (state, next_eval_at);
CREATE INDEX idx_triggers_row ON triggers (source_table, source_row_id, state);
CREATE INDEX idx_triggers_context ON triggers (context_entity_id, state);

CREATE TABLE attention_events (
    event_id TEXT PRIMARY KEY,
    trigger_id TEXT NOT NULL REFERENCES triggers(trigger_id) ON DELETE CASCADE,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_attention_events_created ON attention_events (created_at DESC);

CREATE TABLE delivery_attempts (
    attempt_id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL REFERENCES attention_events(event_id) ON DELETE CASCADE,
    channel_name TEXT NOT NULL,
    status TEXT NOT NULL,               -- 'sent' | 'failed' | 'abandoned'
    error_message TEXT,
    attempted_at TEXT NOT NULL
);

CREATE TABLE owner_preference (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    preference_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

---

## 3. Detailed Milestone Plan (M1 – M7)

Implement strictly in order; pass the full validation gate (`cargo fmt`, `cargo clippy`, `cargo test`, `git diff --check`) after each milestone.

---

### Milestone M1: Turso-Canonical `MemoryStore` + Stable-ID Entities + Graph + Hybrid Search

**Goal:** Remove `git2` and `vault/`, stand up `memory.turso` (`0001_memory_v2.sql`), implement full CRUD for Entities & Knowledge Notes with flexible `fields_json`, auto-versioned `entity_field_history`, alias disambiguation (`resolve_entity`), atomic `merge_entities`, graph queries, and BM25 + vector hybrid search.

#### 1. Core Types (`crates/mnemosyne-core`)
- Add checked newtypes: `EntryId` (`ent_<26-char-ulid>`), `EntityAlias`, `FieldName`, `AttachmentRef` (`attachment:<64-hex-sha256>`).
- Extend `EntryTypeDefinition` with `identifiable: bool` and `tracked_fields: Vec<TrackedFieldSpec { name, track_history, match_key }>`.
- Seed defaults: `person`, `organization`, `project`, `place`, `asset` (`identifiable: true`); `decision`, `preference`, `concept`, `event`, `reference`, `sensitive` (`identifiable: false`).

#### 2. `MemoryStore` (`crates/mnemosyne-store`)
- Drop `git2` from `Cargo.toml` workspace dependencies.
- `create_entry` / `update_entry` / `archive_entry` / `hard_forget_entry` — each runs in a single SQLite transaction that simultaneously updates:
  1. `entries` (storing arbitrary custom fields in `fields_json`)
  2. `entity_aliases` (title + aliases + `match_key` fields)
  3. `entity_field_history` (for any `track_history: true` field whose value changed: close previous row with `valid_to = today`, insert new row with `valid_from = today, valid_to = NULL`)
  4. `entry_links` (extracted from `[[ent_...]]` wikilinks in `body` via `mnemosyne-okf::links`)
  5. `entry_terms` (BM25 postings) + `entry_embeddings` (async or inline when embedder is configured)
- `resolve_entity(query, entry_type?)` -> `Exact(EntrySummary)` | `Ambiguous(Vec<EntityCandidate>)` | `NotFound`.
- `merge_entities(source_id, target_id, merged_body?)` — single ACID transaction:
  1. Merge aliases + add `source.title` as alias on `target`.
  2. Merge `fields_json` (target wins on conflict; differing source fields preserved in `entity_field_history`).
  3. Rewrite `entry_links` and `[[source_id...]]` inside other entries' `body` to `target_id`.
  4. *(Extended in M2)* Rewrite all `EntityRef` / `MultiEntityRef` cells in `tbl_*` + `table_refs` to `target_id`.
  5. Set `source.status = 'archived'`, `source.merged_into = target_id`.
- `graph()` — queries `entries` + `entry_links` (+ `table_refs` derived edges in M2) directly from `memory.turso`.

#### 3. REST & MCP Endpoints (M1)
- `POST /v1/entries`, `GET /v1/entries/{id}`, `PATCH /v1/entries/{id}`, `DELETE /v1/entries/{id}` (archive or hard-forget)
- `GET /v1/entities/resolve`, `POST /v1/entities/merge`, `GET /v1/entities/{id}/history?field=&as_of=`
- `POST /v1/search`, `GET /v1/graph`

#### 4. Acceptance Tests (M1)
- Two `person` entities both titled `"Aram"` (`Aram (ATG)`, `Aram (Electrician)`): `resolve_entity("Aram")` -> `Ambiguous`; `resolve_entity("Aram ATG")` -> `Exact`.
- Arbitrary custom fields in `fields_json` survive round-trip and can be added/removed per entry without altering SQL schema.
- Tracked field `phone` updated twice -> `entity_history(as_of=...)` returns exact historical value.
- `merge_entities` rewrites links + bodies in one transaction and preserves all aliases.

---

### Milestone M2: Relational Tables (`mnemosyne-tables`) + Dynamic `tbl_<slug>` + Attachments + Entity Dossier

**Goal:** Add user-defined relational tables (`salary-history`, `renovation-payments`, `org-memberships`, `gifts`, `vacations`, `todos`) stored directly as typed SQL tables `tbl_<slug_underscored>` in `memory.turso`, with safe parameterized `QuerySpec` compilation, cross-table `JOIN`/`SUM`/`AsOfDate`, binary attachments, and instant Entity Dossiers.

#### 1. New Pure Crate: `crates/mnemosyne-tables` (Zero I/O)
- `schema.rs`: `TableSlug` (`^[a-z][a-z0-9_-]{0,62}$`), `ColumnName` (`^[a-z][a-z0-9_]{0,62}$`, rejects SQLite keywords), `ColumnType` (`Text`, `Integer`, `Decimal { scale }`, `Money { default_currency }`, `Bool`, `Date`, `DateTime`, `Enum { values }`, `EntityRef { target_types }`, `RowRef { target_table }`, `MultiEntityRef { target_types }`, `Attachment`), `TableSchema`, `TableReviewPolicy`.
- `row.rs`: `RowId` (`row_<26-char-ulid>`), `TableRow`, `CellValue`, strict validator against `TableSchema`.
- `query.rs`: typed `QuerySpec` AST (`from`, `joins`, `filters` including `AsOfDate`, `group_by`, `select` with `Col`/`Sum`/`Avg`/`Min`/`Max`/`Count`, `order_by`, `include_archived`, `limit <= 500`, `offset`) + `QuerySpec::compile(&catalog) -> Result<(String, Vec<SqlValue>)>`. **Zero raw SQL interpolation; SQL injection structurally impossible.**

#### 2. Dynamic Table Storage (`crates/mnemosyne-store/src/tables.rs`)
- `create_table(schema)`: inserts into `table_schemas` + executes `CREATE TABLE "tbl_<slug_underscored>" (_row_id TEXT PRIMARY KEY, _status TEXT NOT NULL, _created_at TEXT NOT NULL, _updated_at TEXT NOT NULL, _source TEXT, <typed user cols>)` + creates indexes on all `EntityRef`, `RowRef`, `Date`, and `DateTime` columns.
- `alter_table(slug, ops)`: supports add optional column (`ALTER TABLE ADD COLUMN`), add required column with default backfill, rename column, deprecate/drop column (requires `allow_data_loss: true`).
- `insert_row` / `update_row` / `archive_row` (default soft-archive so `RowRef`s remain valid; hard-delete checks active `table_refs` unless `force: true`): validates cells against `TableSchema` + checks referenced `EntityId`/`RowId` existence, writes to `tbl_<slug>` AND updates `table_refs` in the **same SQLite transaction**.
- Extend `merge_entities` (M1) to also update all `EntityRef` / `MultiEntityRef` columns in every `tbl_*` + `table_refs` inside the same ACID transaction.
- `entity_dossier(entry_id)`: returns Entity + `entity_field_history` + backlinked notes + grouped slices of every table referencing `entry_id` via `table_refs`.

#### 3. Binary Attachments (`crates/mnemosyne-store/src/attachments.rs`)
- Content-addressed store at `<state-dir>/attachments/<sha256[0..2]>/<sha256>.<ext>`.
- Endpoints: `POST /v1/attachments` -> `{ ref: "attachment:<sha256>", mime, bytes }`, `GET /v1/attachments/{sha256}`.

#### 4. REST & MCP Endpoints (M2)
- `GET/POST /v1/tables`, `PATCH/DELETE /v1/tables/{slug}` (MCP: `list_tables`, `create_table`, `alter_table`, `archive_table`).
- `POST /v1/tables/{slug}/rows`, `PATCH/DELETE /v1/tables/{slug}/rows/{row_id}` (MCP: `insert_row`, `update_row`, `archive_row`).
- `POST /v1/tables/query` (MCP: `query_tables`).
- `GET /v1/entities/{id}/dossier` (MCP: `entity_dossier`).

#### 5. Acceptance Tests (M2)
- Join `renovation-payments` + `renovation-budget` -> exact `SUM(amount)` grouped by category.
- `AsOfDate("2025-06-01")` on `salary-history` returns historical salary.
- `entity_dossier(aram_id)` returns Aram's note + `org-memberships` + `salary-history`.
- `merge_entities` atomically updates `salary-history.person_id` and `table_refs`.
- SQL injection / invalid identifier rejection tests in `mnemosyne-tables`.

---

### Milestone M3: Channel-Agnostic Capture API & Atomic `ChangeSet` Engine

**Goal:** Replace legacy `inbox/` with `POST /v1/capture` routing raw input (text, voice transcript, receipt photo, file, passive connector payload) into an **atomic `ChangeSet`** (`NeedsClarification` / `PendingReview` / `Applied` + 1-call `revert`).

#### 1. `ChangeSet` Model (`crates/mnemosyne-core/src/changeset.rs`)
- `ChangeSet { id: ChangeSetId, status, source_kind, source_reference, raw_archive_hash, summary, operations: Vec<ChangeOp>, clarifications: Vec<ClarificationQuestion>, created_at, updated_at }`.
- `ChangeOp`: `CreateEntity`, `UpdateEntity`, `CreateNote`, `InsertRow`, `UpdateRow`, `CreateTrigger` (wired in M4), with `$temp_ref` support for intra-bundle cross-references (e.g., create new `Person` + insert `salary-history` row referencing `$new_person_1` in one atomic commit).
- `ClarificationKind`: `AmbiguousEntity { mention, candidates }`, `MissingField { op_index, field }`, `ConfirmNewEntity { mention, proposed_type }`.

#### 2. Capture Pipeline (`crates/mnemosyne-capture/src/capture.rs`)
1. Archive raw input in `<state-dir>/raw/` (transcribe audio via `TranscriptionModel`; save images to `attachments/` + vision extraction).
2. Secret scan (rejects API keys/private keys).
3. Load live Schema Catalog (`EntryTypeDefinition`s + `TableSchema`s).
4. Nonce-fenced LLM routing call -> structured candidate `ChangeOp`s with verbatim quotes.
5. Deterministic server-side resolution & validation:
   - Resolve entity mentions via `entity_aliases` + context hints (`Exact` / `Ambiguous` -> clarification / `NotFound` -> confirmation).
   - Validate all row ops against `TableSchema` (missing required columns -> clarification).
6. State assignment:
   - Unanswered clarifications -> `NeedsClarification`.
   - All targets `auto_apply` + owner-direct source + no conflicts -> **execute single SQLite transaction**, store `undo_log_json`, return `Applied`.
   - Otherwise -> `PendingReview`.

#### 3. Atomic Commit & 1-Call Revert (`crates/mnemosyne-store/src/changeset.rs`)
- `commit_changeset`: executes all `ChangeOp`s in **one SQLite transaction**, capturing before-snapshots into `undo_log_json`, sets `status = 'applied'`.
- `revert_changeset`: verifies current state matches post-apply snapshots (or returns `409 Conflict` if modified later), restores before-snapshots in **one SQLite transaction**, sets `status = 'reverted'`.

#### 4. REST & MCP Endpoints (M3)
- `POST /v1/capture` (MCP: `capture`)
- `GET /v1/changesets`, `GET /v1/changesets/{id}` (MCP: `list_changesets`, `get_changeset`)
- `POST /v1/changesets/{id}/{resolve|commit|reject|revert}` (MCP: `resolve_changeset`, `commit_changeset`, `reject_changeset`, `revert_changeset`)

#### 5. Acceptance Tests (M3)
- Two Arams exist: capture with `"ATG"` resolves cleanly to Aram #1; without `"ATG"` returns `NeedsClarification` -> `POST /resolve` -> `POST /commit` commits `InsertRow` + `CreateNote` in one transaction.
- `auto_apply` expense capture -> `POST /revert` restores exact prior DB state.

---

### Milestone M4: Unified Triggers & Attention Engine (Prospective Memory)

**Goal:** Replace `set_reminders` with unified `Trigger`s (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`) stored in `memory.turso`, with reactive re-evaluation on table edits and Push vs. Pull hygiene.

#### 1. Trigger Conditions (`crates/mnemosyne-notify/src/trigger.rs`)
- `Once { at }`, `Cron { expr, timezone }`, `Deadline { due, lead_days }`
- `DataDateRelative { table, row_id, date_column, offset_days, deliver_at_local }` — recomputes `next_eval_at` immediately inside the same transaction whenever `(table, row_id)` is updated!
- `DataThreshold { query: QuerySpec, operator, threshold, cooldown_hours }`
- `Drift { entity_id, max_silence_days, check_tables }`
- `Context { context_kind: Person | Project | Place | Tag, entity_id }` (`DeliveryMode::PullOnly` — never pushes; surfaced in briefings)

#### 2. Scheduler & Briefing (`crates/mnemosyne-server/src/scheduler.rs`)
- Emits `AttentionEvent`s to configured `DeliveryChannel`s (`webhook`, `log`) for `Push` triggers and batched daily/weekly `Digest`s.
- REST & MCP: `POST/GET /v1/triggers`, `POST /v1/triggers/{id}/{done|snooze|dismiss}`, `GET /v1/briefing?entity_id=&scope=today|week|context`.

#### 3. Acceptance Tests (M4)
- Updating `vacations.start_date` for `Aram` from `2027-03-10` to `2027-03-20` atomically shifts `DataDateRelative(offset_days = -2)` from `2027-03-08` to `2027-03-18`.
- `DataThreshold` fires once when `SUM > budget` and respects `cooldown_hours`.
- `Context(Person, aram_id)` never pushes; appears in `GET /v1/briefing?entity_id=<aram_id>`.

---

### Milestone M5: Unified Query, Analysis & Privacy-Aware Read Routing

**Goal:** Combine SQL (`QuerySpec`) + Graph Dossier + Hybrid Search into cited Q&A (`POST /v1/ask`) and longitudinal analysis (`POST /v1/analyze`) with strict local-only routing for sensitive data.

- Add `ModelRoute::SensitiveChat` (local/self-hosted provider only; **never falls back** to cloud). Any query touching a `sensitive: true` entry or table routes strictly to `SensitiveChat` (or returns `403` / deterministic raw data without LLM synthesis if unconfigured).
- Planner LLM emits a deterministic **Retrieval Plan** (`QuerySpec`s + `EntityDossier` + `Briefing` + `HybridSearch`); server runs all math/lookups in SQLite; Synthesizer LLM produces cited prose (`[row:row_...]`, `[entry:ent_...]`).
- Presets for `POST /v1/analyze`: `entity_dossier_brief` (1:1 prep), `budget_vs_actual`, `self_patterns` (energy, project activity, completed/dropped triggers, reflections).

---

### Milestone M6: Obsidian / OKF Export & Thin External Clients (`cli`, `web`, `telegram`)

1. **Obsidian / OKF Export (`crates/mnemosyne-server/src/service/export.rs`):**
   - `POST /v1/export/obsidian` (and `mnemosyne-cli export obsidian <dir>`): exports `memory.turso` into a clean folder of OKF `.md` files (`entries/<type>/<slug>.md` with YAML frontmatter, `[[Human Title]]` wikilinks rewritten from `ent_<ulid>`, and an appended Markdown summary table of related rows for each Entity) + `tables/<slug>.csv` + optional full JSON snapshot (`export json`).
2. **`mnemosyne-cli`:** `entity`, `note`, `table`, `attach`, `capture`, `changeset`, `trigger`, `brief`, `ask`, `export`.
3. **`mnemosyne-web`:** Tables tab (filter/sort/inline-edit/sum footer/CSV), Entity Dossier page (profile + field history + notes + related table slices), Graph tab (direct from `memory.turso`), ChangeSets tab (grouped review + inline clarification + 1-click Undo), Briefing tab.
4. **`mnemosyne-telegram`:** thin client forwarding text/voice/photo to `POST /v1/capture`, rendering `ChangeSet` 3 states (Undo / Clarification buttons / Confirm card), and delivering pushed `AttentionEvent`s.
5. **Passive Connector Spec (`docs/connectors.md`):** `POST /v1/capture` contract for external helpers (bank SMS, calendar, Git hooks, wearable transcripts, DAS IoT events).

---

### Milestone M7: Docs & NixOS VM Verification

1. Update `docs/architecture.md`, `docs/implementation-plan.md`, `docs/user-guide.md`, and `AGENTS.md` to reflect the Turso-canonical single-`<state-dir>` architecture.
2. Update `deploy/mnemosyne.nix` and `deploy/vm-test.nix` (remove `vault` git setup; verify `<state-dir>/memory.turso`, `attachments/`, `raw/` under systemd hardening) and pass `nix flake check`.

---

### Milestone M8: Explicit Ordered Model Routes & User-Controlled Sensitivity

**Goal:** Remove artificial `self_hosted_capable` adapter restrictions and implicit `chat`/`sensitive_chat` fallbacks; replace with **8 explicit routes** (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`), each configured as an **ordered list of `ModelTarget`s**, plus a user-controlled `allow_sensitive: bool` flag on each provider.

#### 1. Model & Config Changes (`mnemosyne-llm`, `mnemosyne-config`)
- **Drop `self_hosted_capable` from `AdapterDescriptor`.** Replace with user-controlled `allow_sensitive: bool` (default `false`) on `ProviderConfig` / `StoredProvider` (editable via `put_provider` / Web UI Admin → Models).
- **Replace `LlmTask` with 8 explicit variants (no `Chat`, no `SensitiveChat`, zero implicit cross-route fallbacks):**
  - `Capture`, `Plan`, `Ask`, `Analyze`, `Agent`, `Vision`, `Transcribe`, `Embed`.
- **Ordered model list per route (`TaskRoutes`):**
  - Each route maps to `Vec<ModelTarget>` (ordered list: `[{ provider, model, max_output_tokens?, reasoning_effort?, dimensions? }, ...]`).
  - `ModelRouter::chat_for(task, sensitive: bool)` / `embed_for(sensitive: bool)` / `transcribe_for(sensitive: bool)`:
    - Takes the ordered list for `task`.
    - When `sensitive == true`, filters candidates to those whose provider has `allow_sensitive == true`.
    - If the resulting list is empty: returns `Err(LlmError::SensitiveModelRequired)` (when `sensitive == true` and unfiltered list was non-empty) or `Err(LlmError::NotConfigured(task))`.
    - Wraps the eligible ordered list in a `FallbackChatModel` / `FallbackEmbeddingModel` / `FallbackTranscriptionModel` that tries candidates strictly in order on retryable/provider failures (timeout, `429`, `5xx`, network error, provider error) and returns an explicit error if all fail.
- **No implicit fallbacks:** `agent` does NOT fall back to `chat`; `analyze` does NOT fall back to `ask`; empty list = explicit error.

#### 2. Server & Sensitivity Propagation (`mnemosyne-server`, `mnemosyne-capture`)
- **Reads (`ask`, `analyze`, `agent`):**
  - `ask`: Planner uses `LlmTask::Plan` (`sensitive = request.sensitive.unwrap_or(false)`). After deterministic retrieval, `is_sensitive_data_present` checks retrieved entries/tables -> Synthesizer uses `LlmTask::Ask` with `sensitive = sensitive_touched`.
  - `analyze`: Synthesizer uses `LlmTask::Analyze` with `sensitive = sensitive_touched`.
  - `converse` (`agent`): uses `LlmTask::Agent` (if tool call returns a `sensitive: true` entry/table during a conversation turn, enforce `allow_sensitive` or refuse before sending tool output to a non-sensitive model!).
- **Writes & Raw Inputs (`capture`, `vision`, `transcribe`, `embed`):**
  - Add optional `sensitive: bool` (default `false`) on `POST /v1/capture` and `POST /v1/transcribe`.
  - `capture` uses `LlmTask::Capture` with `sensitive = request.sensitive`.
  - `transcribe` uses `LlmTask::Transcribe` with `sensitive = request.sensitive`.
  - `embed`: for `sensitive: true` entries, call `embed_for(true)` (skip embedding silently if no `allow_sensitive` embedder is configured rather than leaking sensitive text to an untrusted embedder).
- **Admin API (`put_provider`, `route_task`):**
  - `put_provider` accepts `allow_sensitive: bool`.
  - `route_task` accepts `{ task: LlmTask, targets: Vec<ModelTarget> }` (empty `targets` clears the route).

#### 3. Client & Docs Updates (`mnemosyne-cli`, `mnemosyne-web`, `docs/`)
- **`mnemosyne-web` Admin → Models:** add `Allow sensitive data` checkbox on providers; render ordered model list editor (add/remove/move up/move down) for each of the 8 routes (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`).
- **`mnemosyne-cli`:** add `--sensitive` flag on `capture` and `transcribe`; update `admin show` output for ordered route lists + `allow_sensitive`.
- **Docs:** update `README.md`, `AGENTS.md`, `docs/architecture.md`, `docs/user-guide.md`, `docs/connectors.md`, and `deploy/vm-test.nix`.

#### 4. Acceptance Tests (M8)
1. **Ordered failover:** route `ask = [failing_provider, working_provider]` -> tries #1, fails over cleanly to #2; when both fail -> returns explicit error.
2. **Empty route = explicit error:** unconfigured `analyze` route returns explicit error even when `ask` is configured (zero implicit fallback).
3. **Owner-controlled `allow_sensitive`:**
   - `anthropic` provider with `allow_sensitive: true` IS allowed for sensitive `ask`/`analyze` (no artificial `self_hosted_capable` rejection!).
   - `ask = [untrusted_fast (allow_sensitive=false), trusted_claude (allow_sensitive=true)]` -> normal query hits `untrusted_fast`; sensitive query skips `untrusted_fast` and hits `trusted_claude`!
   - When no candidate in the route has `allow_sensitive: true` -> returns `403` (`sensitive_model_required`) or raw data when `allow_raw_fallback: true`.
4. **Raw capture & embed sensitivity:** `POST /v1/capture` with `sensitive: true` routes only to `allow_sensitive: true` providers; sensitive entry skips non-sensitive embedder.
5. Full validation: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test --workspace`, `git diff --check`, and `nix flake check`.

---

## 4. Guardrails for the Implementation Agent

1. **One milestone = one reviewable step:** report decisions and test results after each milestone; never push unasked.
2. **Keep `mnemosyne-tables` 100% pure:** write unit + `proptest` tests for `schema.rs`, `row.rs`, and `query.rs` (including SQL-injection rejection) before wiring `mnemosyne-store`.
3. **Maintain REST ↔ MCP parity** (`crates/mnemosyne-server/src/parity.rs`): every REST operation has a matching MCP tool sharing the same checked request struct.
4. **Transaction discipline:** `commit_changeset`, `revert_changeset`, `merge_entities`, and `update_row` + `DataDateRelative` trigger recomputation must each run inside a single SQLite transaction.
