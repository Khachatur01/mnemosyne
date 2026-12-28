# Mnemosyne: Architecture

## 1. Guiding principles
1. **Turso SQLite (`memory.turso`) is the single canonical ACID store.** Entities, knowledge notes, links, BM25 terms, dense vectors, dynamic relational tables (`tbl_<slug>`), cross-references (`table_refs`), `ChangeSet`s, and unified `Trigger`s all live in one ACID database under `<state-dir>`. There is no git vault and no separate disposable index cache.
2. **OKF / Obsidian is an interchange format.** OKF Markdown with YAML frontmatter and `[[wikilinks]]` is parsed for body links and materialized on demand (`POST /v1/export/obsidian`) alongside RFC-4180 CSV table exports and canonical JSON snapshots (`POST /v1/export/json`).
3. **The service is the only writer.** Clients interact strictly through the authenticated REST (`/v1/*`) and MCP (`/mcp`) gateway so schema validation, quote verification, temporal history tracking, and transactional `table_refs`/`DataDateRelative` updates always hold.
4. **Atomic `ChangeSet` capture with review & 1-call undo.** Natural-language captures and passive connector events go through nonce-fenced extraction and deterministic validation into a `ChangeSet` (`needs_clarification`, `pending_review`, or `applied` for `auto_apply` tables from owner-direct sources), with inverse snapshots (`undo_log_json`) for atomic 1-call `revert`.
5. **Provenance & privacy boundaries.** Every entry and table row records its sources/attribution; extracted items require verbatim quotes verified against the archived raw source. Sensitive operations (`sensitive: true` entries, tables, captures, queries, or audio) filter the explicit route's ordered candidates to providers marked `allow_sensitive: true` by the owner, with zero implicit cross-route fallback.
6. **One owner.** The service serves one person via `<state-dir>/admin.token`; there are no users, roles, scopes, or inner access control.

## 2. Component overview

```mermaid
flowchart TB
  subgraph Clients["External Thin Clients (Zero Routing Logic)"]
    TG[mnemosyne-telegram]
    WEB[mnemosyne-web SPA]
    CLI[mnemosyne-cli]
    MCP_C[MCP Agents]
    CONN[Passive Connectors]
  end

  subgraph Server["mnemosyne-server (REST /v1/* + MCP /mcp)"]
    CRUD[Entries, Entities & Tables API]
    CAP[Capture Router -> Atomic ChangeSet]
    TRIG[Unified Trigger & Attention Engine]
    ASK[Query & Analysis Planner: SQL + Dossier + Search]
    EXP[Obsidian / OKF / CSV / JSON Exporter]
  end

  subgraph StateDir["Single Canonical State Directory (<state-dir>)"]
    DB[(memory.turso — Single ACID Store:\nentries + entity_aliases + entity_field_history + entry_links\n+ entry_terms + entry_embeddings + table_schemas + tbl_<slug> + table_refs\n+ changesets + triggers + attention_events + delivery_attempts)]
    CFG[(config.turso + master.key + admin.token)]
    AUX[(notify.turso + jobs.turso)]
    ATTACH[(attachments/<sha256[0..2]>/<sha256>.<ext>)]
    RAW[(raw/<sha256[0..2]>/<sha256>)]
  end

  Clients --> CRUD & CAP & ASK & EXP
  CAP --> RAW & DB
  CRUD --> DB & ATTACH
  ASK --> DB
  TRIG --> DB
  TRIG -- AttentionEvent / Reminder webhook --> Clients
  EXP --> DB
```

| Component | Responsibility |
|---|---|
| Gateway (`mnemosyne-server`) | REST (`/v1/*`) and MCP Streamable HTTP (`/mcp`) endpoints enforcing strict parity (`parity.rs`) and owner-token auth |
| `MemoryStore` (`mnemosyne-store`) | Single ACID store over `memory.turso`: entity/note CRUD, `resolve_entity`, atomic `merge_entities`, `entity_field_history`, `entity_dossier`, dynamic `tbl_<slug>` tables, `table_refs`, BM25 + vector hybrid search, `ChangeSet` commit/revert, triggers & briefing |
| Relational Tables (`mnemosyne-tables`) | Pure schema & column type system (12 types), row validation, and parameterized `QuerySpec` SQL compiler (zero raw SQL interpolation) |
| Capture Pipeline (`mnemosyne-ingest`) | Raw archive -> secret scan -> catalog load -> nonce-fenced LLM multi-op extraction -> verbatim quote verification -> entity disambiguation & schema check -> `ChangeSet` |
| Unified Trigger & Attention Engine (`mnemosyne-notify` + scheduler) | Evaluates `Once`, `Cron`, `Deadline`, `DataDateRelative` (reactively updated on table row edits), `DataThreshold`, `Drift`, and `Context` (`PullOnly`) triggers; delivers `Push` and batched `Digest` `AttentionEvent`s over `DeliveryChannel`s (`log`, `webhook`) and builds `BriefingReport`s |
| Query & Analysis Planner (`ask` / `analyze`) | Plans deterministic `QuerySpec`s (`plan` route), runs math in SQLite, and synthesizes cited prose (`[row:row_...]`, `[entry:ent_...]`) on `ask` / `analyze` with owner-controlled `allow_sensitive` filtering |
| LLM Router (`mnemosyne-llm`) | Routes 8 explicit tasks (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) over ordered `ModelTarget` chains with `allow_sensitive` filtering; hosts the shared assistant loop (`POST /v1/converse`) |
| Exporter (`service/export.rs`) | On-demand Obsidian/OKF Markdown (`[[Human Title]]` links + related table slices) + RFC-4180 CSV (`tables/<slug>.csv`) and canonical JSON v2 snapshot |

## 3. Canonical state directory (`<state-dir>`)

```text
<state-dir>/
├── admin.token                        # Single-owner bearer token (0640)
├── master.key                         # 32-byte AES-256-GCM key for sealing secrets (0600)
├── config.turso                       # Append-only configuration revisions + sealed secrets
├── memory.turso                       # Canonical ACID database (0001_memory_v2.sql)
├── notify.turso                       # Legacy reminder state & delivery log
├── jobs.turso                         # Background ingest queue
├── attachments/<xx>/<sha256>.<ext>    # Content-addressed binary files (max 25 MiB)
└── raw/<xx>/<sha256>                  # Immutable raw capture/ingest archive
```

- **Real `hard_forget`:** Deleting an entry or row permanently removes its database rows (`DELETE` + `VACUUM`-compatible SQL cleanup) without needing git history/ODB rewrites.
- **No `git2` or `index.turso`:** Links, BM25 terms, embeddings, and `table_refs` are updated atomically inside the same SQLite transaction as every entry/table mutation.

## 4. Knowledge & relational data model
- **Entities (`is_entity = 1`):** Default seed types `person`, `organization`, `project`, `place`, `asset` (plus custom `identifiable: true` types). Carry immutable `ent_<26-char-ulid>` IDs, optional `slug`, `aliases`, arbitrary `fields_json`, and `tracked_fields` (`track_history` writes `entity_field_history` intervals; `match_key` populates `entity_aliases`).
- **Knowledge Notes (`is_entity = 0`):** Default seed types `decision`, `preference`, `concept`, `event`, `reference`, `sensitive` (`extractable: false`). Carry `body` Markdown with `[[ent_<ulid>]]` or `[[ent_<ulid>|Label]]` wikilinks tracked in `entry_links`.
- **Lifecycle states:** `active`, `contested`, `stale`, `archived` (with `inbox` retained in core lifecycle parsing for compatibility).
- **Claim attribution:** `stated-by-owner`, `stated-by-other`, `ai-inferred`.
- **Relational Tables:** User-defined schemas stored in `table_schemas`, backed by `tbl_<slug_underscored>` tables with system columns (`_row_id` as `row_<ulid>`, `_status`, `_created_at`, `_updated_at`, `_source`) and typed user columns (`text`, `integer`, `decimal`, `money`, `bool`, `date`, `datetime`, `enum`, `entity_ref`, `row_ref`, `multi_entity_ref`, `attachment`). Every `EntityRef`, `MultiEntityRef`, and `RowRef` is reverse-indexed in `table_refs` inside the row-write transaction.

## 5. Owner and access
- **One owner.** On first start `mnemosyne-server` writes a random bearer token to `<state-dir>/admin.token` (mode 0640). Every client presents that token and may do everything; anything else gets 401. `mnemosyne-server --state-dir ... reset-admin-token` writes a new token.
- **Owner names** in configuration identify which speakers in captured/ingested sources receive `stated-by-owner` attribution.
- **Privacy routing:** Each of the 8 explicit routes holds an ordered `Vec<ModelTarget>` with zero implicit cross-route fallback. When sensitive entries (`sensitive: true` or type `sensitive`), sensitive tables, sensitive captures/transcriptions, or sensitive `converse` tool results are touched, only candidates whose provider has `allow_sensitive: true` are eligible (`403 sensitive_model_required`, `allow_raw_fallback`, or skipped untrusted embedding if none is eligible).

## 6. Deployment (NixOS) & external clients
- **NixOS module (`deploy/mnemosyne.nix`):** Runs `mnemosyne-server` as a hardened systemd unit (`StateDirectory = "mnemosyne"`, `ProtectSystem = "strict"`, `MemoryDenyWriteExecute = true`, etc.) with state in `/var/lib/mnemosyne`, plus optional `mnemosyne-web` and `mnemosyne-telegram` units.
- **`mnemosyne-web`:** Optional static SPA + `/api/*` pass-through to `mnemosyne-server`. Holds no state or secrets and enforces a strict CSP.
- **`mnemosyne-telegram`:** Optional external bot with its own state directory (`/var/lib/mnemosyne-telegram`), web setup page/API, sealed secrets (`state.json` + `master.key`), and `POST /reminders` push receiver. Forwards text/voice/files to `POST /v1/capture` / `/v1/ingest/file`, renders `ChangeSet` states (Undo / Clarification buttons / Commit & Reject), delivers `AttentionEvent`s, and runs the assistant loop over MCP.
