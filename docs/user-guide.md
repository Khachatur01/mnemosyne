# Mnemosyne: User Guide

This guide explains how to set up and use Mnemosyne v2 (Personal World Model): managing entities and knowledge notes, building relational tables and attachments, capturing raw input into atomic `ChangeSet`s, configuring unified triggers and briefings, asking privacy-aware questions, exporting to Obsidian/CSV or JSON, connecting AI agents over MCP, and configuring the server. For the design behind it, see [`architecture.md`](architecture.md); for passive webhooks, see [`connectors.md`](connectors.md); for build and development, see the [README](../README.md).

Examples use a standalone server at `http://127.0.0.1:8080` and web UI at `http://127.0.0.1:8081`.

**Contents**

1. [Ideas you need](#1-ideas-you-need)
2. [First start](#2-first-start)
3. [The web UI](#3-the-web-ui)
4. [The command line](#4-the-command-line)
5. [Entities & knowledge notes](#5-entities--knowledge-notes)
6. [Relational tables & attachments](#6-relational-tables--attachments)
7. [Capturing & reviewing ChangeSets](#7-capturing--reviewing-changesets)
8. [Searching, dossiers & asking](#8-searching-dossiers--asking)
9. [Unified triggers, briefings & notifications](#9-unified-triggers-briefings--notifications)
10. [Exporting (Obsidian / CSV / JSON)](#10-exporting-obsidian--csv--json)
11. [Connecting AI agents (MCP)](#11-connecting-ai-agents-mcp)
12. [Configuration](#12-configuration)
13. [Running the service](#13-running-the-service)
14. [Troubleshooting](#14-troubleshooting)
15. [Reference](#15-reference)

---

## 1. Ideas you need

**One owner.** The service belongs to one person, its owner. There are no other users, roles, or permissions: every client (the web UI, the CLI, AI agents, the Telegram bot) uses the same **owner token**, a secret string the server writes to `admin.token` in its state directory. Whoever holds the token may do everything; a request without it gets `401`. Give it only to programs you trust with all of your world model.

**Single canonical state directory (`<state-dir>`).** All canonical knowledge, relational tables, `ChangeSet`s, `capture_jobs`, and triggers live in one Turso SQLite ACID database: `<state-dir>/memory.turso`. Uploaded binary files live content-addressed in `<state-dir>/attachments/`, raw capture payloads in `<state-dir>/raw/`, and encrypted configuration in `<state-dir>/config.turso` + `master.key`. There is no git repository (`vault/`) and no separate `jobs.turso`, `notify.turso`, or index database.

**Entities vs. knowledge notes.**
- **Entities (`is_entity: true`, `ent_<26-char-ulid>`):** People, organizations, projects, places, and assets that persist over time. Entities support **aliases** (`entity_aliases`), **disambiguation** (`resolve`), **atomic merges** (`merge`), and **auto-versioned temporal field history** (`entity_field_history` for tracked fields such as `phone`, `email`, `role`, `address`).
- **Knowledge notes (`is_entity: false`, `ent_<26-char-ulid>`):** Decisions, preferences, concepts, events, references, and sensitive notes. Connect to entities and each other via `[[ent_<ulid>]]` or `[[ent_<ulid>|Label]]` wikilinks.

**Entry types.** A new server starts with 11 seed types (`person`, `organization`, `project`, `place`, `asset` with `identifiable: true`; `decision`, `preference`, `concept`, `event`, `reference`, `sensitive` with `extractable: false`). You can edit, add, or remove types at any time in **Admin → Entry types**.

**Lifecycle & provenance.** Every entry has a `status` (`active`, `contested`, `stale`, `archived`), `sources`, optional `author`, and `attribution` (`stated-by-owner`, `stated-by-other`, or `ai-inferred`). Entries and tables marked `sensitive: true` (or type `sensitive`) are only sent to providers whose `allow_sensitive` flag is enabled by the owner.

**Relational tables.** Structured, repeatable records (expenses, salary history, memberships, vacations, budgets, todos) live in user-defined typed tables (`tbl_<slug>`) inside `memory.turso` with 12 column types (including `money`, `enum`, `entity_ref`, `row_ref`, `multi_entity_ref`, and `attachment`). Every `entity_ref` / `row_ref` is reverse-indexed in `table_refs` so **Entity Dossiers** load all related rows in one query.

**Atomic `ChangeSet` capture.** `POST /v1/capture` routes natural-language notes, transcripts, attachments, and passive connector payloads into a single `ChangeSet` (`chg_<ulid>`) that can create/update entities, notes, table rows, and triggers together (using `$temp_ref`s for intra-bundle links):
- `needs_clarification`: an ambiguous entity mention or missing required field waits for your answer.
- `pending_review`: resolved and ready for you to commit or reject.
- `applied`: owner-direct captures targeting only `auto_apply` tables apply immediately and store an `undo_log_json` for 1-call `revert`.

**Unified triggers & briefings.** Time-based (`once`, `cron`, `deadline`) and data/attention-driven (`data_date_relative`, `data_threshold`, `drift`, `context`) triggers live in `memory.turso` (`trg_<ulid>`). Editing a table row atomically recalculates any linked `data_date_relative` trigger in the same transaction; `context` triggers stay pull-only and surface in **Briefings**.

---

## 2. First start

### On NixOS

The module runs `mnemosyne` (server) and optionally `mnemosyne-web` (web UI) and `mnemosyne-telegram` (Telegram bot):

```bash
systemctl status mnemosyne mnemosyne-web mnemosyne-telegram
journalctl -u mnemosyne -f              # server log, including attention events sent to log channels
```

On first start the server initializes `<state-dir>/memory.turso`, `config.turso`, `master.key`, and writes the owner token to `/var/lib/mnemosyne/admin.token` (readable by the `mnemosyne` group):

```bash
cat /var/lib/mnemosyne/admin.token          # if your user is in the `mnemosyne` group
sudo cat /var/lib/mnemosyne/admin.token     # otherwise
```

### Standalone

```bash
mnemosyne-server --state-dir ~/mnemosyne-state --listen 127.0.0.1:8080
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

The server prints where it wrote `admin.token`.

### Setup checklist

Open the web UI, sign in with the owner token, and go to **Settings**:

1. **Models & Routes → Add Provider.** Add an `openai-compatible` provider (e.g. local Ollama at `http://127.0.0.1:11434/v1` or llama.cpp) or an `anthropic` provider, and enable **Allow sensitive data** (`allow_sensitive: true`) only on providers you trust with sensitive entries, tables, captures, or audio. Configure ordered fallback lists for whichever of the 8 explicit routes you use (there are no implicit cross-route fallbacks):
   - `capture` for `POST /v1/capture` extraction into `ChangeSet`s.
   - `plan` for planning deterministic retrieval in `POST /v1/ask`.
   - `ask` for synthesizing cited answers in `POST /v1/ask`.
   - `analyze` for synthesizing presets in `POST /v1/analyze`.
   - `agent` for the tool-calling Assistant (`POST /v1/converse`, Telegram bot).
   - `vision` for visual/image tasks.
   - `transcribe` for audio/voice transcription (`POST /v1/transcribe`, audio `capture_file`).
   - `embed` for vector embeddings (search and indexing; skipped for sensitive items if no `allow_sensitive` embedder is listed).
2. **General & History → Owner Names.** Set the names you go by in notes and transcripts so capture attributes your statements as `stated-by-owner`.
3. **Triggers & Notifications → Add Channel.** Add a `log` channel (e.g. `journal`) or a `webhook` channel, and configure trigger tick intervals.
4. Optionally connect AI agents ([MCP](#11-connecting-ai-agents-mcp)) and the [Telegram bot](#telegram-bot).

Every settings change takes effect immediately without a restart.

---

## 3. The web UI

Sign in with the owner token (`admin.token`). Tick **Keep me signed in on this device** to persist it in `localStorage`; otherwise it stays in `sessionStorage` until the tab closes. Press `Cmd/Ctrl + K` anywhere to open **Quick Jump** across entries, entities, and tables, and switch between light, dark, and system theme in the rail footer.

| View | What you do there |
|---|---|
| **Today** | Quick Capture hero card (text, drag-and-drop receipts/files, voice audio transcription, and `Sensitive` lock toggle) with inline 3-state `ChangeSet` results (`applied` 1-click Undo, `needs_clarification` buttons, `pending_review` Confirm/Discard), auto-hidden review queue, and **Today / This Week / By Context** briefings with guided `+ New Trigger` modal |
| **Ask** | Unified segmented workspace: **Ask** (natural-language Q&A with clickable `[entry:...]` and `[row:...]` citations + collapsible retrieval proof), **Analyze** (guided presets for 1:1 Entity Brief, Budget vs Actual, and Self-Patterns), and **Chat** (multi-turn tool-calling assistant) |
| **Knowledge** | Instant search + type filter pills + **List \| Graph** toggle + `+ New` entry/entity modal; opening any entry shows a two-column **Entity Dossier / Note** view with Markdown, related table slices, context triggers, profile fields, aliases, temporal field history, backlinks, local graph, Edit, Merge, and Archive / Hard Forget |
| **Tables** | Table sidebar with row counts, `Sensitive` lock, and `auto` badge; visual **+ New Table** column builder (all 12 column types); clean spreadsheet grid with filter, column sort, clickable resolved entity chips, tabular money formatting, attachment preview/download, numeric totals footer, CSV export, row editor modal, and schema manager |
| **Capture Jobs** | Prominent **Bulk File Capture** dropzone and file picker (`.txt`, `.md`, `.json`, `.pdf`, `.docx`, audio via `POST /v1/capture/file`, with `Sensitive` toggle) and live **Background Capture Jobs** queue with auto-refresh, cancel, retry, and links to review created `ChangeSet`s in **Today** |
| **Export** | On-demand portable world-model exports (**Obsidian Archive `.tar`**, **Obsidian Bundle `.json`**, and **Full JSON Backup**), with an option to include archived entries & tables |
| **Settings** | Four sub-tabs: **Models & Routes** (`allow_sensitive` providers + 8 explicit ordered routes with live model fetch), **Triggers & Notifications** (owner prefs, channels, scheduler timing, attention events), **Entry Types** (`identifiable` & `tracked_fields`), and **General & History** (owner names, custom instructions, capture settings, config revision log) |

The web UI sets a strict Content Security Policy (`default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'`) and renders all untrusted text and Markdown exclusively via DOM text nodes with zero `innerHTML` or `outerHTML` assignments.

---

## 4. The command line

`mnemosyne-cli` talks to the REST API. Point it at the server and owner token:

```bash
export MNEMOSYNE_URL=http://127.0.0.1:8080
export MNEMOSYNE_TOKEN_FILE=/var/lib/mnemosyne/admin.token   # or MNEMOSYNE_TOKEN=...
mnemosyne-cli whoami
```

Add `--json` to any command for raw JSON output. Run `mnemosyne-cli <command> --help` for full options.

```bash
mnemosyne-cli create --type person --title "Aram Grigoryan" --alias Aram --field phone="+374-91-000111"
mnemosyne-cli get ent_01J...
mnemosyne-cli search "passport"
mnemosyne-cli entity dossier ent_01J...
mnemosyne-cli table create --file expenses.json
mnemosyne-cli table insert expenses --cell vendor="Spark Electric" --cell amount=148.75 --cell paid_on=2026-12-28
mnemosyne-cli capture --text "Paid Spark Electric $148.75 on 2026-12-28"
mnemosyne-cli changeset list
mnemosyne-cli brief --scope today
mnemosyne-cli ask "How much did I spend at Spark Electric?"
mnemosyne-cli export obsidian ./obsidian-export
```

---

## 5. Entities & knowledge notes

Create entries directly (`mnemosyne-cli create`, `POST /v1/entries`, MCP `create_entry`) or via `POST /v1/capture`:

- **IDs & slugs:** Every entry gets an immutable `ent_<26-char-ulid>` ID. You may optionally give a human-readable `slug` (e.g. `people/aram-grigoryan`).
- **Custom fields (`fields`):** Store arbitrary JSON key-value pairs per entry without changing SQL schemas.
- **Tracked fields (`tracked_fields`):** Configured per `EntryType` in Admin:
  - `track_history: true`: every change to that field automatically closes the prior `entity_field_history` interval (`valid_to = today`) and opens a new row (`valid_from = valid_from or today`). Query history with `mnemosyne-cli entity history <entry_id> [--field NAME] [--as-of YYYY-MM-DD]`.
  - `match_key: true`: indexes the field value into `entity_aliases` (`alias_kind = 'match_field'`) so `resolve_entity` and `CapturePipeline` can disambiguate entities by email, phone, organization, domain, serial, etc.
- **Disambiguation & atomic merge:**
  - `mnemosyne-cli entity resolve "Aram"` returns `exact`, `ambiguous` (with candidates), or `not_found`.
  - `mnemosyne-cli entity merge --source ent_... --target ent_...` atomically merges aliases and fields, rewrites `entry_links` and `[[source_id]]` body wikilinks, updates all `EntityRef` / `MultiEntityRef` cells in every `tbl_*` table and `table_refs`, and marks the source entry `archived` with `merged_into`.
- **Archive vs. hard-forget:** `mnemosyne-cli rm <entry_id>` archives by default (`status = 'archived'`); `mnemosyne-cli rm <entry_id> --hard` permanently deletes the entry and its index rows from `memory.turso`.

---

## 6. Relational tables & attachments

### Relational tables (`mnemosyne-tables`)

Create typed SQL tables stored directly as `tbl_<slug_underscored>` in `memory.turso`:

- **Valid column types:** `text`, `integer`, `decimal` (`scale`), `money` (`default_currency`), `bool`, `date`, `datetime`, `enum` (`values`), `entity_ref` (`target_types`), `row_ref` (`target_table`), `multi_entity_ref` (`target_types`), `attachment`.
- **System columns** automatically managed on every row: `_row_id` (`row_<ulid>`), `_status` (`active` / `archived`), `_created_at`, `_updated_at`, `_source`.
- **Review policy:** Each table has `review_policy`: `pending_review` (default) or `auto_apply` (allows owner-direct captures to apply immediately with 1-call `revert`).
- **Sensitivity:** Marking a table `sensitive: true` restricts `ask`/`analyze` (and `converse` tool reads) to providers with `allow_sensitive: true`.

```bash
# Example schema JSON
cat <<'EOF' > payments.json
{
  "slug": "renovation-payments",
  "title": "Renovation Payments",
  "description": "Contractor and material payments",
  "review_policy": "auto_apply",
  "columns": [
    { "name": "payee", "column_type": { "kind": "entity_ref", "target_types": ["person", "organization"] }, "required": true },
    { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
    { "name": "paid_on", "column_type": { "kind": "date" }, "required": true },
    { "name": "receipt", "column_type": { "kind": "attachment" }, "required": false }
  ]
}
EOF

mnemosyne-cli table create --file payments.json
mnemosyne-cli table insert renovation-payments \
  --cell payee=ent_01J... \
  --cell 'amount={"amount":1250.5,"currency":"USD"}' \
  --cell paid_on=2026-12-28
mnemosyne-cli table query --from renovation-payments --limit 50
```

`QuerySpec` (`POST /v1/tables/query`) supports `joins`, `filters` (including `as_of_date`), `group_by`, aggregates (`col`, `sum`, `avg`, `min`, `max`, `count`), `order_by`, `include_archived`, `limit` (<= 500), and `offset`, compiled strictly to parameterized SQL with zero raw SQL interpolation.

### Binary attachments

Upload receipts, PDFs, or images up to 25 MiB into content-addressed storage (`<state-dir>/attachments/<sha256[0..2]>/<sha256>.<ext>`):

```bash
mnemosyne-cli attach put receipt.jpg       # prints attachment:<sha256>
mnemosyne-cli attach get <sha256> -o out.jpg
```

---

## 7. Capturing & reviewing ChangeSets

`POST /v1/capture` (`mnemosyne-cli capture`) replaces the legacy `inbox/` workflow:

1. Scans content for secrets (rejects API keys/private keys with `400`).
2. Stores the raw payload immutably in `<state-dir>/raw/`.
3. Loads the live catalog (`EntryType`s + active `TableSchema`s) and sends nonce-fenced input to the `chat` model.
4. Verifies every proposed operation's verbatim quote against the source text, resolves entity mentions against `entity_aliases`, and validates table cells against `TableSchema`.
5. Assigns one initial state:
   - **`needs_clarification`:** Resolve via `mnemosyne-cli changeset resolve <id> --answer q_01=ent_...` (or web UI / Telegram buttons).
   - **`pending_review`:** Commit with `mnemosyne-cli changeset commit <id>` (all operations execute in one SQLite transaction, resolving any `$temp_ref`s) or discard with `mnemosyne-cli changeset reject <id>`.
   - **`applied`:** Returned automatically when an owner-direct source (`cli`, `web`, `telegram`, `mcp`, `owner`, `direct`, `voice`, `manual`) writes only to `auto_apply` tables. Undo atomically anytime with `mnemosyne-cli changeset revert <id>` (returns `409 Conflict` if a later edit modified the affected rows/entries).

> **Passive connectors** (e.g. `bank-sms`, `google-calendar`, `git-hook`, `wearable-voice`, `das-iot`) always stage in `pending_review` or `needs_clarification`. See [`docs/connectors.md`](connectors.md).

### Background batch & file capture (`/v1/capture/batch`, `/v1/capture/file`)

For bulk multi-part documents or audio/PDF/DOCX files (max 25 MiB), `mnemosyne-cli capture-batch`, `capture-file`, and `transcribe` run through the background `capture_jobs` worker backed by `memory.turso`:

| Input | Handling |
|---|---|
| `.txt`, `.log`, `.csv`, `.html`, UTF-8 text | Plain text |
| `.md`, `.markdown` | Markdown |
| `.json` | Chat transcript (`chat-json`) if structured as messages, otherwise text |
| `.pdf` | Extracted text layer (scans without text are refused) |
| `.docx` | Extracted paragraph text |
| Audio (`.ogg`, `.oga`, `.opus`, `.mp3`, `.m4a`, `.wav`, `.webm`, `.flac`, `.aac`, `.mp4`) | Transcribed via the `transcribe` route |

---

## 8. Searching, dossiers & asking

- **Hybrid search (`POST /v1/search`, `mnemosyne-cli search`):** Combines BM25 term scoring (`entry_terms`) with vector cosine similarity (`entry_embeddings`, when `embed` is routed), weighted by lifecycle status and `stale_after`.
- **Entity Dossier (`GET /v1/entities/{id}/dossier`, `mnemosyne-cli entity dossier`):** Returns the entity, `entity_field_history`, `backlinked_notes`, and grouped rows from every relational table referencing the entity via `table_refs`.
- **Natural-language `ask` (`POST /v1/ask`, `mnemosyne-cli ask`):**
  1. The planner generates a `RetrievalPlan` (`QuerySpec`s, entity lookups, briefings, hybrid searches).
  2. The server runs all queries/aggregations deterministically in `memory.turso`.
  3. The synthesizer writes cited prose (`[row:row_...]`, `[entry:ent_...]`).
  4. **Privacy routing:** If any retrieved entry or table is `sensitive: true` (or type `sensitive`), or `sensitive: true` was passed on `ask`, `plan`/`ask`/`analyze` filter strictly to candidates whose provider has `allow_sensitive: true`. If no eligible candidate exists, the server returns `403` (`sensitive_model_required`) — or raw deterministic retrieval data without LLM prose when `--allow-raw-fallback` / `allow_raw_fallback: true` is passed.
- **Presets (`POST /v1/analyze`, `mnemosyne-cli analyze`):**
  - `entity_dossier_brief` (`--entity ent_...`)
  - `budget_vs_actual` (via `--file` or `--json-body` specifying `payments_table`, `budget_table`, `group_by_column`, `amount_column`, `budget_column`)
  - `self_patterns` (via `--file` or `--json-body` specifying `from_date`, `to_date`, optional `include_tables`)

---

## 9. Unified triggers, briefings & notifications

### Unified triggers (`memory.turso`)

Create triggers via `POST /v1/triggers` (`mnemosyne-cli trigger create`) or inside `ChangeSet`s:

| Condition kind | Meaning | Default delivery |
|---|---|---|
| `once` | Fire once at RFC 3339 timestamp `at` | `push` |
| `cron` | Fire on cron expression `expr` in `timezone` | `push` |
| `deadline` | Fire on `lead_days` before `due`, on `due`, and overdue | `push` |
| `data_date_relative` | Linked to `(table, row_id, date_column)` with `offset_days` and `deliver_at_local`; **atomically recomputes `next_eval_at`** inside the same SQLite transaction whenever that row is updated | `push` |
| `data_threshold` | Evaluates a scalar `QuerySpec` against `operator` (`gt`, `gte`, `lt`, `lte`, `eq`) and `threshold` with `cooldown_hours` | `push` |
| `drift` | Flags when an entity has no updates/table activity for `max_silence_days` | `push` |
| `context` | Attaches a note/trigger to an entity/project/place/tag (`pull_only`; never pushes) | `pull_only` |

Delivery modes: `push` (immediate `AttentionEvent`), `digest` (batched), or `pull_only` (briefings only). Manage triggers with `mnemosyne-cli trigger {list,get,done,snooze,dismiss}`, notification preferences with `mnemosyne-cli notify {show,set}`, and recent fired events with `mnemosyne-cli attention`.

### Briefings

Pull due triggers, context triggers, drift warnings, and stale entries via `GET /v1/briefing?scope=today|week|context&entity_id=...`:

```bash
mnemosyne-cli brief --scope today
mnemosyne-cli brief --scope context --entity ent_01J...
```

### Telegram bot

`mnemosyne-telegram` runs as an optional standalone service with its own state directory (`/var/lib/mnemosyne-telegram`), web setup page (`http://127.0.0.1:8082/`), and sealed secrets:

1. Sign in with the server's `admin.token`, set the `@BotFather` token, and generate a one-time pairing code (`/link CODE`).
2. Plain messages talk to the assistant (`agent` route or the bot's own configured model); voice messages, photos, and files are forwarded to Mnemosyne (`/v1/capture` and `/v1/capture/file`).
3. `/capture TEXT` calls `POST /v1/capture` and renders interactive inline buttons for all 3 `ChangeSet` states (1-click **Revert/Undo** when `applied`, inline clarification buttons when `needs_clarification`, **Commit** / **Reject** when `pending_review`).
4. Pushed `AttentionEvent`s arrive at `POST /attention` (authenticated with the shared push secret) with **Done** and **Snooze** buttons; use `/changesets`, `/triggers`, and `/brief` anytime.

---

## 10. Exporting (Obsidian / CSV / JSON)

Materialize a portable snapshot of `memory.turso` at any time:

- **Obsidian / OKF bundle (`POST /v1/export/obsidian`, `mnemosyne-cli export obsidian <dir>`):**
  - Writes `entries/<folder>/<slug>.md` with YAML frontmatter, rewrites `[[ent_<ulid>]]` wikilinks to `[[Human Title]]` (preserving code spans/blocks), and appends Markdown summary tables of all related table rows on each Entity.
  - Writes `tables/<slug>.csv` using RFC-4180 CSV escaping.
  - Path traversal (`..`, absolute paths) is strictly rejected by `write_obsidian_bundle`.
- **Canonical JSON snapshot (`POST /v1/export/json`, `mnemosyne-cli export json <file|->`):**
  - Exports version 2 JSON containing `entries`, `table_schemas`, `tables`, `triggers`, and `changesets`.

---

## 11. Connecting AI agents (MCP)

AI clients connect to Streamable HTTP at `POST /mcp` with `Authorization: Bearer <owner token>`:

```bash
claude mcp add --transport http mnemosyne http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer $(cat /var/lib/mnemosyne/admin.token)"
```

Every REST operation (except `/healthz`) has a matching MCP tool enforced by `crates/mnemosyne-server/src/parity.rs`:

- **Entries & Entities:** `create_entry`, `get_entry`, `update_entry`, `delete_entry`, `resolve_entity`, `merge_entities`, `entity_history`, `entity_dossier`, `search`, `graph`
- **Tables & Attachments:** `list_tables`, `create_table`, `get_table`, `alter_table`, `archive_table`, `insert_row`, `get_row`, `update_row`, `archive_row`, `query_tables`, `put_attachment`, `get_attachment`
- **Capture & ChangeSets:** `capture`, `capture_batch`, `capture_file`, `transcribe`, `capture_jobs`, `capture_job`, `cancel_capture_job`, `retry_capture_job`, `list_changesets`, `get_changeset`, `resolve_changeset`, `commit_changeset`, `reject_changeset`, `revert_changeset`
- **Triggers, Briefing & Q&A:** `list_triggers`, `create_trigger`, `get_trigger`, `done_trigger`, `snooze_trigger`, `dismiss_trigger`, `get_briefing`, `notification_preferences`, `list_attention_events`, `ask_world`, `analyze_world`, `converse`
- **Export:** `export_obsidian`, `export_json`
- **Session & Admin:** `whoami`, `admin_overview`, `administer`, `admin_history`, `provider_models`

---

## 12. Configuration

Configuration lives in `<state-dir>/config.turso` (with API keys and webhook tokens encrypted with AES-256-GCM under `<state-dir>/master.key`) and is edited strictly via **Admin** in the web UI, `mnemosyne-cli admin`, `POST /v1/admin/actions`, or MCP `administer`. Concurrent edits against a stale revision return `409 Conflict`.

### Admin actions

| Action | Purpose |
|---|---|
| `put_model_provider` | Add/update an `openai-compatible` or `anthropic` provider (`base_url`, `allow_sensitive`, `api_key`, `timeout_seconds` / `no_timeout`, `max_retries`, `options`) |
| `remove_model_provider` | Remove an unused provider and its stored key |
| `route_task` | Assign ordered `targets` for `capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, or `embed` (empty `targets` clears the route) |
| `put_channel` | Add/update a `log` or `webhook` (`url`, `timeout_seconds`, `bearer_token`) channel |
| `remove_channel` | Remove a delivery channel |
| `update_triggers` | Set `tick_seconds`, `max_attempts`, `max_delivery_age_hours` |
| `update_capture` | Set `max_part_chars`, `max_parts`, `max_source_bytes`, `duplicate_similarity`, `related_similarity`, `max_neighbors`, `min_confidence` |
| `set_owner_names` | Set names identifying the owner in sources |
| `set_instructions` | Set custom `assistant` or `capture` prompt instructions (max 8000 chars) |
| `put_entry_type` | Add/update an entry type (`name`, `folder`, `description`, `extractable`, `identifiable`, `tracked_fields`) |
| `remove_entry_type` | Remove an entry type (cannot remove the last one) |

---

## 13. Running the service

### State directory & backups

| Path | Contents | Back up? |
|---|---|---|
| `memory.turso` | Canonical world model DB (entries, tables, search, changesets, capture jobs, triggers, attention events) | Yes |
| `config.turso` | Configuration revisions and encrypted secrets | Yes |
| `master.key` | Key for stored secrets (mode 0600) | Yes, keep private |
| `attachments/` | Uploaded binary attachments | Yes |
| `raw/` | Immutable archived raw sources | Yes |
| `admin.token` | Owner token (mode 0640) | Optional (`reset-admin-token` regenerates) |

To back up cleanly, stop the service, archive `<state-dir>`, and start it again (or use `mnemosyne-cli export json` / `export obsidian` for portable snapshots while online):

```bash
sudo systemctl stop mnemosyne
sudo tar -C /var/lib -czf mnemosyne-$(date +%F).tar.gz mnemosyne
sudo systemctl start mnemosyne
```

### Rotating a leaked owner token

```bash
sudo systemctl stop mnemosyne
sudo -u mnemosyne mnemosyne-server --state-dir /var/lib/mnemosyne reset-admin-token
sudo systemctl start mnemosyne
cat /var/lib/mnemosyne/admin.token
```

---

## 14. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| HTTP 401 / "That token was not accepted" | Use the current token from `<state-dir>/admin.token` (`mnemosyne-cli whoami`) |
| `403` on `ask`, `analyze`, `capture`, `converse`, or `transcribe` touching sensitive data | No provider in the route's ordered `targets` has `allow_sensitive: true`; enable **Allow sensitive data** on a trusted provider (or pass `allow_raw_fallback: true` / `--allow-raw-fallback` on `ask`/`analyze` for deterministic data without LLM synthesis) |
| "Not available on this server: no model is routed for task `…`" | Configure at least one target for that explicit task in **Admin → Models** (there are no cross-route fallbacks) |
| HTTP 409 on `changeset revert` | An entry or row touched by the `ChangeSet` was modified after commit; inspect and edit manually instead |
| HTTP 409 on admin change | Another change committed first; reload and retry |
| "contains what looks like a … key; remove it" | Capture detected an API key or private key and refused to store it |
| No pushed triggers | Ensure a channel (`log` or `webhook`) is configured in **Settings → Triggers & Notifications**, the trigger's `delivery_mode` is `push` or `digest` (not `pull_only`), and check `journalctl -u mnemosyne` |

---

## 15. Reference

### CLI commands

| Command | Purpose |
|---|---|
| `whoami` | Verify token and inspect available entry types |
| `create`, `get` (`read`), `edit`, `rm [--hard]` | Direct CRUD on entries/entities |
| `search <query> [--type T] [--entity-only] [--include-archived] [--as-of D]` | Hybrid search |
| `entity {resolve,merge,dossier,history}` | Entity disambiguation, atomic merge, dossier, temporal field history |
| `table {list,create,get,insert,update,archive,query}` | Relational table schemas, rows, and `QuerySpec` queries |
| `attach {put,get}` | Upload/download content-addressed attachments |
| `capture [FILE\|-] [--text TEXT] [--attach REF]... [--sensitive]` | Capture into an atomic `ChangeSet` (`--sensitive` routes to `allow_sensitive` models and skips untrusted embedders) |
| `changeset {list,get,resolve,commit,reject,revert}` | Inspect and act on `ChangeSet`s |
| `trigger {list,create,get,done,snooze,dismiss}` | Manage unified triggers |
| `brief [--scope today\|week\|context] [--entity ID]` | Pull attention briefing |
| `ask <question...> [--as-of D] [--allow-raw-fallback] [--sensitive]` | Privacy-aware Q&A (`plan` + `ask` routes) |
| `analyze [--preset P] [--entity ID] [--file F\|--json-body J]` | Run `entity_dossier_brief`, `budget_vs_actual`, or `self_patterns` (`analyze` route) |
| `export obsidian <dir> [--include-archived]` | Export OKF `.md` + `tables/*.csv` bundle |
| `export json <file\|-> [--include-archived]` | Export canonical JSON v2 snapshot |
| `graph [--include-archived]` | Knowledge graph nodes & edges |
| `chat [message...]` | Interactive assistant (`POST /v1/converse`, `agent` route) |
| `capture-batch`, `capture-file`, `transcribe [--sensitive]`, `capture-jobs`, `capture-job`, `capture-cancel`, `capture-retry` | Background capture queue and audio transcription (`transcribe` route) |
| `notify {show,set}`, `attention` | Notification preferences and recent attention events |
| `admin {show,apply,models,history}` | Live server configuration |

### NixOS options (`deploy/mnemosyne.nix`)

| Option | Default | Meaning |
|---|---|---|
| `services.mnemosyne.enable` | `false` | Run `mnemosyne-server` |
| `services.mnemosyne.listenAddress` | `"127.0.0.1:8080"` | Server bind address |
| `services.mnemosyne.extraWritablePaths` | `[]` | Extra directories outside `/var/lib/mnemosyne` the server may write to |
| `services.mnemosyne.environmentFile` | `null` | Environment file for the server unit |
| `services.mnemosyne.installCli` | `true` | Install `mnemosyne-cli` and set `MNEMOSYNE_URL` |
| `services.mnemosyne.url` | `"http://${listenAddress}"` | URL local clients use |
| `services.mnemosyne.web.enable` | `false` | Run `mnemosyne-web` |
| `services.mnemosyne.web.listenAddress` | `"127.0.0.1:8081"` | Web UI bind address |
| `services.mnemosyne.web.upstream` | `config.services.mnemosyne.url` | Upstream server URL |
| `services.mnemosyne.web.timeoutSeconds` | `300` | Upstream API call timeout |
| `services.mnemosyne.telegram.enable` | `false` | Run `mnemosyne-telegram` |
| `services.mnemosyne.telegram.listenAddress` | `"127.0.0.1:8082"` | Bot setup page & push receiver address |
| `services.mnemosyne.telegram.upstream` | `config.services.mnemosyne.url` | Upstream server URL |
| `services.mnemosyne.telegram.botTokenFile` | `null` | Optional initial Telegram bot token file |
| `services.mnemosyne.telegram.pushSecretFile` | `null` | Optional initial attention push secret file |
| `services.mnemosyne.telegram.telegramApiUrl` | `"https://api.telegram.org"` | Telegram Bot API base URL |
