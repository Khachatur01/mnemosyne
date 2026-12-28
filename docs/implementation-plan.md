# Mnemosyne: Implementation Plan

Builds on [`docs/architecture.md`](architecture.md) and [`docs/world-model-plan.md`](world-model-plan.md).

## 1. Repository layout (Cargo workspace)

| Crate | Purpose |
|---|---|
| `mnemosyne-core` | Pure domain types: checked newtypes (`EntryId`, `EntrySlug`, `ChangeSetId`, `TriggerId`, `AttachmentRef`, `TableSlug`, `ColumnName`, `RowId`, `TempRef`), `EntryType`/`TrackedFieldSpec`, `LifecycleStatus`, `ClaimAttribution`, `ChangeSet`/`ChangeOp`/`ClarificationQuestion`, `TriggerState`/`TriggerConditionKind`/`DeliveryMode` (zero I/O) |
| `mnemosyne-tables` | Pure relational table schema, 12 `ColumnType`s, `TableRow`/`CellValue` validation, and parameterized `QuerySpec` SQL compiler (zero I/O) |
| `mnemosyne-okf` | OKF Markdown + YAML frontmatter serializer/parser and `[[wikilink]]` parser/rewriter for interchange & Obsidian export |
| `mnemosyne-store` | Turso-canonical `MemoryStore` (`memory.turso`, `migrations/0001_memory_v2.sql`), `AttachmentStore` (`attachments/`), `RawArchive` (`raw/`), BM25 tokenizer/ranking & vector search, dynamic `tbl_<slug>` tables + `table_refs`, `ChangeSet` undo log, atomic `merge_entities`, unified triggers & briefing |
| `mnemosyne-llm` | Explicit 8-route ordered model router (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`), `allow_sensitive` filtering, adapters (`openai-compatible`, `anthropic`), capture/query/synthesis prompts, shared `agent` tool loop, and test doubles (`HashingEmbedder`, `ScriptedChatModel`) |
| `mnemosyne-capture` | `CapturePipeline` (`ChangeSet` extraction, quote verification, entity disambiguation, schema validation), file/PDF/DOCX/audio handling, secret scan, background `capture_jobs` queue (`memory.turso`) |
| `mnemosyne-config` | Append-only configuration revisions and AES-256-GCM sealed secrets (`config.turso` + `master.key`) |
| `mnemosyne-notify` | Pure unified `Trigger` condition validation, `NotificationPreference` model, schedule/briefing math (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`), `DeliveryChannel` (`log`, `webhook`) |
| `mnemosyne-server` | Binary (`mnemosyne-server`): REST (`/v1/*`), MCP Streamable HTTP (`/mcp`) with `parity.rs` enforcement, owner token, admin API, live reconfiguration, background trigger scheduler & capture worker, `ask`/`analyze`, Obsidian/CSV & JSON export |
| `mnemosyne-cli` | Binary (`mnemosyne-cli`): full REST client & CLI covering entries, entities, tables, attachments, capture, capture jobs, changesets, triggers, briefing, notify/attention, ask, analyze, export, chat, admin |
| `mnemosyne-web` | Binary (`mnemosyne-web`): static SPA (`assets/`, no build step, strict CSP) and `/api/*` pass-through |
| `mnemosyne-telegram` | Binary (`mnemosyne-telegram`): thin Telegram bot client with its own setup page/API, sealed state, `POST /attention` push receiver, capture/changeset/trigger cards, and assistant loop |

## 2. Milestones (Mnemosyne v2 — Personal World Model)

Mnemosyne was rebuilt from the v1 git-vault design (archived in earlier milestone history) to the Turso-canonical single-`<state-dir>` Personal World Model specified in [`docs/world-model-plan.md`](world-model-plan.md):

- **M1 — Turso-Canonical `MemoryStore` + Stable-ID Entities + Graph + Hybrid Search (Complete):**
  - Removed `git2`, `vault/`, and `mnemosyne-index`. Stood up `memory.turso` (`migrations/0001_memory_v2.sql`).
  - Added `EntryId` (`ent_<26-char-ulid>`), `EntrySlug`, `EntityAlias`, `FieldName`, `AttachmentRef`, and `EntryType` (`identifiable`, `tracked_fields` with `track_history` and `match_key`; 11 seed types).
  - Implemented single-transaction CRUD (`create_entry`, `update_entry`, `archive_entry`, `hard_forget_entry`), `resolve_entity` (`Exact` / `Ambiguous` / `NotFound`), `entity_field_history` (`as_of`), atomic `merge_entities`, link graph, and BM25 + dense vector hybrid search.
  - *Verified:* `crates/mnemosyne-store/tests/memory_v2.rs`, REST & MCP parity tests.

- **M2 — Relational Tables (`mnemosyne-tables`) + Dynamic `tbl_<slug>` + Attachments + Entity Dossier (Complete):**
  - Added pure `mnemosyne-tables` crate with `TableSlug`, `ColumnName` (rejecting SQLite reserved words), 12 `ColumnType`s (`Text`, `Integer`, `Decimal`, `Money`, `Bool`, `Date`, `DateTime`, `Enum`, `EntityRef`, `RowRef`, `MultiEntityRef`, `Attachment`), strict row validation, and parameterized `QuerySpec` compilation (`JOIN`, `AsOfDate`, aggregates, `GROUP BY`, `ORDER BY`, `limit <= 500`).
  - Implemented dynamic `tbl_<slug_underscored>` tables with `table_refs` reverse indexing, schema evolution (`alter_table`, `archive_table`), `AttachmentStore` (`<state-dir>/attachments/`), `merge_entities` `EntityRef`/`MultiEntityRef` rewriting, and `entity_dossier`.
  - *Verified:* unit & `proptest` SQL-injection/identifier checks in `mnemosyne-tables`, `crates/mnemosyne-store/tests/tables_v2.rs`, `crates/mnemosyne-server/tests/tables_and_dossier.rs`.

- **M3 — Channel-Agnostic Capture API & Atomic `ChangeSet` Engine (Complete):**
  - Replaced legacy `inbox/` routes with `POST /v1/capture` and `/v1/changesets/*`.
  - Implemented `ChangeSet` (`needs_clarification`, `pending_review`, `applied`, `reverted`, `rejected`), `$temp_ref` intra-bundle references, `ClarificationQuestion` resolution (`ambiguous_entity`, `missing_field`, `confirm_new_entity`), `CapturePipeline` (raw archive, secret scan, catalog-aware nonce-fenced extraction, verbatim quote check, deterministic disambiguation/validation), atomic `commit_changeset`, and 1-call `revert_changeset` with conflict checking (`409 Conflict`).
  - *Verified:* `crates/mnemosyne-server/tests/capture_and_changesets.rs`.

- **M4 — Unified Triggers & Attention Engine (Complete):**
  - Implemented unified `Trigger`s (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`) stored in `memory.turso`, with `Push`/`Digest`/`PullOnly` delivery modes and `BriefingReport` (`today`, `week`, `context`).
  - Reactive `DataDateRelative` trigger recomputation runs inside the same SQLite transaction as `update_row` / `insert_row`.
  - Scheduler (`scheduler.rs`) evaluates due triggers, delivers `AttentionEvent`s (individual pushes and batched digests) via `DeliveryChannel` (`log`, `webhook`) with retry and abandonment tracking.
  - *Verified:* `crates/mnemosyne-store/tests/triggers_v2.rs`, `crates/mnemosyne-server/tests/triggers_and_briefing.rs`.

- **M5 — Unified Query, Analysis & Privacy-Aware Read Routing (Complete):**
  - Implemented `POST /v1/ask` and `POST /v1/analyze` (`entity_dossier_brief`, `budget_vs_actual`, `self_patterns`): Retrieval Planner generates deterministic `QuerySpec`/dossier/briefing/search calls, server executes all queries/math in SQLite, Synthesizer produces cited prose (`[row:row_...]`, `[entry:ent_...]`) with privacy gating whenever any touched table or entry is sensitive (or returning deterministic raw data with `allow_raw_fallback: true` / `403` when no sensitive-capable model is eligible).
  - *Verified:* `crates/mnemosyne-server/tests/ask_and_analyze.rs`.

- **M6 — Obsidian / OKF Export & Thin External Clients (Complete):**
  - Implemented on-demand `POST /v1/export/obsidian` (OKF `.md` files with `[[Human Title]]` links and entity related-row summary tables + `tables/<slug>.csv` RFC-4180 CSVs) and `POST /v1/export/json` (canonical v2 JSON snapshot).
  - Updated `mnemosyne-cli` (`entity`, `table`, `attach`, `capture`, `changeset`, `trigger`, `brief`, `ask`, `analyze`, `export`), `mnemosyne-web` (`Tables`, `Entity Dossier`, `ChangeSets`, `Briefing`, `Ask`), and `mnemosyne-telegram` (capture, 3-state `ChangeSet` cards with Undo/Clarification/Confirm buttons, `AttentionEvent` pushes).
  - Documented the passive connector webhook contract in [`docs/connectors.md`](connectors.md).
  - *Verified:* `crates/mnemosyne-server/tests/export.rs`, `crates/mnemosyne-cli` bundle path-safety tests, `crates/mnemosyne-web/tests/web_and_proxy.rs`, `crates/mnemosyne-telegram/tests/chat_flow.rs` & `http_api.rs`.

- **M7 — Documentation & NixOS VM Verification (Complete):**
  - Updated `AGENTS.md`, `README.md`, `docs/architecture.md`, `docs/implementation-plan.md`, and `docs/user-guide.md` to reflect the Turso-canonical single-`<state-dir>` architecture.
  - Updated `flake.nix`, `deploy/package.nix`, `deploy/mnemosyne.nix`, and `deploy/vm-test.nix` to remove obsolete `vault/`/`git` assumptions and exercise the v2 end-to-end flow under systemd hardening.

- **M8 — Explicit Ordered Model Routes & User-Controlled Sensitivity (Complete):**
  - Removed adapter-level `self_hosted_capable` restrictions; added owner-controlled `allow_sensitive: bool` (default `false`) to `ProviderConfig` and `put_model_provider`.
  - Replaced `LlmTask::Chat` / `SensitiveChat` with 8 explicit ordered `Vec<ModelTarget>` routes (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) with zero implicit cross-route fallback and `FallbackChatModel`/`FallbackEmbeddingModel`/`FallbackTranscriptionModel`.
  - Wired explicit sensitivity enforcement across `/v1/capture`, `/v1/ask`, `/v1/analyze`, `/v1/converse` (re-routing/refusal before leaking sensitive tool outputs), `/v1/transcribe`, and embeddings (skipping non-`allow_sensitive` embedders), plus `mnemosyne-cli` (`--sensitive`, `admin show`), `mnemosyne-web` Admin UI, docs, and `deploy/vm-test.nix`.
  - *Verified:* `crates/mnemosyne-llm/tests/providers.rs`, `crates/mnemosyne-capture/src/capture.rs`, `crates/mnemosyne-server/tests/{administration,ask_and_analyze,capture_and_changesets,conversation}.rs`.
