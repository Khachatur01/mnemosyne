# Mnemosyne agent guide

Entry point for agents working in this repository.

## Project at a glance
- An always-on, single-user **Personal World Model** service (Rust). All canonical knowledge lives in a single `<state-dir>` owned exclusively by the service, with **Turso SQLite (`<state-dir>/memory.turso`) as the single canonical ACID store** plus content-addressed binary blobs under `attachments/` and immutable source captures under `raw/`. There is no git repository (`git2` / `vault/`) and no separate disposable index (`mnemosyne-index`).
- One owner: every client presents the owner token from `<state-dir>/admin.token`, which may do everything; any other request gets 401. There are no users, roles, token scopes, or audit log.
- **Four pillars in `memory.turso`:**
  1. **Entities & Knowledge Notes (`entries`):** immutable `ent_<26-char-ulid>` IDs, optional `slug`, arbitrary JSON `fields_json`, `entity_aliases` (`resolve_entity` / `merge_entities`), `entity_field_history` (auto-versioned temporal tracking), `entry_links` (graph edges), `entry_terms` (BM25), and `entry_embeddings` (dense vectors).
  2. **Relational Tables (`mnemosyne-tables`):** user-defined schemas (`table_schemas`) backed by typed `tbl_<slug_underscored>` SQL tables and a reverse `table_refs` index, compiled safely from typed `QuerySpec` ASTs with zero raw SQL interpolation.
  3. **Atomic `ChangeSet` Capture (`changesets`):** `POST /v1/capture` routes text/transcripts/attachments through nonce-fenced extraction and deterministic entity/schema resolution into `needs_clarification`, `pending_review`, or `applied` (with inverse `undo_log_json` for 1-call `revert`), replacing the legacy `inbox/` workflow.
  4. **Unified Triggers & Attention (`triggers`, `attention_events`, `delivery_attempts`):** prospective memory (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`) with reactive re-evaluation on table row edits, `Push`/`Digest`/`PullOnly` delivery modes, and `GET /v1/briefing`.
- **OKF / Obsidian** (`mnemosyne-okf`) is an interchange format used for parsing `[[wikilinks]]` and on-demand export (`POST /v1/export/obsidian`, `POST /v1/export/json`).
- The server takes only `--state-dir` and `--listen` (plus subcommand `reset-admin-token`). State in `<state-dir>`: `memory.turso`, `config.turso` + `master.key`, `notify.turso`, `jobs.turso`, `attachments/`, `raw/`, and `admin.token`.
- Design & planning documents: [`docs/architecture.md`](docs/architecture.md), [`docs/implementation-plan.md`](docs/implementation-plan.md), [`docs/world-model-plan.md`](docs/world-model-plan.md), and [`docs/connectors.md`](docs/connectors.md). Usage: [`docs/user-guide.md`](docs/user-guide.md) (keep it in step with user-visible changes).

## Constraints
- Rust edition 2024, resolver 3. Descriptive names; no one-letter identifiers except tiny loop indices.
- `mnemosyne-core` and `mnemosyne-tables` do **no network or DB I/O** and contain no web/framework types. `mnemosyne-okf` does no I/O; unknown frontmatter keys must survive a round trip.
- Make invalid states unrepresentable: request types parse into checked values (`mnemosyne_core::checked` newtypes: `EntryId`, `EntrySlug`, `ChangeSetId`, `TriggerId`, `AttachmentRef`, `TableSlug`, `ColumnName`, `RowId`, `TempRef`, `Fraction`, `NonZero*`, `LeadDays`) and tagged enums with `#[serde(deny_unknown_fields)]`; cross-field rules live in `TryFrom` from a wire struct. SQL identifiers in `mnemosyne-tables` reject reserved keywords and invalid patterns; `QuerySpec` compiles only to parameterized SQL.
- Model output is untrusted: source text is fenced with a per-call random nonce, extracted items require verbatim quotes verified against the source, and LLM-proposed `ChangeOp`s / `RetrievalPlan`s are validated against live schemas and existing IDs before storing or executing.
- Privacy-aware ordered routing: `LlmTask` has 8 explicit routes (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`), each holding an ordered `Vec<ModelTarget>` with **zero implicit cross-route fallbacks**. Each provider carries an owner-controlled `allow_sensitive: bool` (default `false`); sensitive operations filter candidates to `allow_sensitive: true` providers and fail with `403 sensitive_model_required` (or skip untrusted embedders / return raw results when `allow_raw_fallback: true`) if none is eligible.
- No vendor concepts outside adapters: the core speaks generic terms (chat, embeddings, `max_output_tokens`, `reasoning_effort`, `dimensions`); each model provider is an `Adapter` in `mnemosyne-llm` (`AdapterDescriptor`). Delivery channels follow the same pattern (`DeliveryChannel`).
- Tests never call real model providers: use `ScriptedChatModel`, `HashingEmbedder` (test doubles, not providers), or a loopback fake server; tests that configure models through the admin API point an `openai-compatible` provider at a loopback fake.
- Transaction discipline: `commit_changeset`, `revert_changeset`, `merge_entities`, and `insert_row`/`update_row` + `DataDateRelative` trigger recomputation each execute within a single SQLite transaction in `memory.turso`.
- Configuration has no config file and no Nix settings: it changes only through the admin API (`AdminAction`, REST `/v1/admin/actions`, MCP `administer`, `mnemosyne-cli admin`), validated and applied via `MnemosyneService::reconfigure` before committing a revision in `config.turso`. Secrets are sealed with AES-256-GCM under `master.key` and never leave the server. `ServerConfig` (TOML) remains only as a seed for tests and embedding.
- REST and MCP parity: REST (`/v1/*`) and MCP (`/mcp`) offer the same functions through the same `MnemosyneService` calls. Every REST route needs its MCP counterpart (and vice versa) registered in `crates/mnemosyne-server/src/parity.rs` (only `/healthz` is REST-only); update `mnemosyne-cli` and `mnemosyne-web` alongside API changes.

## Status (Mnemosyne v2 — Personal World Model)
- **M1 complete:** Turso-canonical `MemoryStore` (`migrations/0001_memory_v2.sql`), `git2` and `mnemosyne-index` removed, stable `ent_<ulid>` entities + knowledge notes with `fields_json`, `entity_aliases` disambiguation (`resolve_entity`), `entity_field_history`, atomic `merge_entities`, link graph, and BM25 + vector hybrid search inside `memory.turso`.
- **M2 complete:** Pure `mnemosyne-tables` crate (`TableSchema`, 12 `ColumnType`s, strict row validation, parameterized `QuerySpec` SQL compiler), dynamic `tbl_<slug_underscored>` tables + `table_refs` reverse index, content-addressed `AttachmentStore` (`attachments/`), and `entity_dossier` endpoint.
- **M3 complete:** Channel-agnostic `CapturePipeline` (`POST /v1/capture`), `ChangeSet` model with `$temp_ref` intra-bundle references, `NeedsClarification` / `PendingReview` / `Applied` lifecycle, atomic `commit_changeset` and 1-call `revert_changeset` via `undo_log_json`, replacing legacy `inbox/`.
- **M4 complete:** Unified `Trigger` engine (`Once`, `Cron`, `Deadline`, `DataDateRelative`, `DataThreshold`, `Drift`, `Context`) in `memory.turso`, reactive `DataDateRelative` recomputation inside row-update transactions, `Push`/`Digest`/`PullOnly` delivery, and `GET /v1/briefing` (`today` / `week` / `context`).
- **M5 complete:** Deterministic SQL/dossier/briefing/search retrieval planning and cited synthesis (`[row:row_...]`, `[entry:ent_...]`) for `POST /v1/ask` and `POST /v1/analyze` (`entity_dossier_brief`, `budget_vs_actual`, `self_patterns`).
- **M6 complete:** On-demand Obsidian/OKF Markdown + RFC-4180 CSV export (`POST /v1/export/obsidian`) and canonical JSON snapshot (`POST /v1/export/json`), updated `mnemosyne-cli` (`entity`, `table`, `attach`, `capture`, `changeset`, `trigger`, `brief`, `ask`, `analyze`, `export`), `mnemosyne-web` v2 UI (`Tables`, `Entity Dossier`, `ChangeSets`, `Briefing`, `Ask`), `mnemosyne-telegram` v2 capture/changeset/attention support, and [`docs/connectors.md`](docs/connectors.md).
- **M7 complete:** Documentation (`AGENTS.md`, `README.md`, `docs/*`) and NixOS packaging/module/VM test (`flake.nix`, `deploy/*`) aligned with the Turso-canonical single-`<state-dir>` v2 architecture.
- **M8 complete:** Explicit 8-route ordered `ModelTarget` routing (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`), zero implicit cross-route fallback, and owner-controlled `allow_sensitive: bool` provider trust across capture, planning, synthesis, tool-calling converse, transcription, embeddings, CLI, and Web UI.

## Validation
```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace'
git diff --check
nix flake check
```
