# Mnemosyne

An always-on **Personal World Model** service, written in Rust.

All canonical state lives in a single state directory (`<state-dir>`), backed by **Turso SQLite (`memory.turso`) as the single canonical ACID database** alongside content-addressed binary blobs (`attachments/` and `raw/`) and encrypted configuration (`config.turso` + `master.key`). OKF Markdown / Obsidian (`entries/*.md` + `tables/*.csv`) and JSON snapshots are produced on demand via export rather than acting as the internal storage engine.

- **One owner.** The service serves one person. Every client presents the owner token from `<state-dir>/admin.token`; it may do everything, and any other request is refused with 401.
- **Entities, Notes & Relational Tables.** Identifiable entities (`person`, `organization`, `project`, `place`, `asset`) get stable `ent_<ulid>` IDs, alias disambiguation (`resolve`), temporal field history (`phone`, `role`, `address`), and atomic entity merges. Knowledge notes (`decision`, `preference`, `concept`, `event`, `reference`, `sensitive`) connect via `[[wikilinks]]`. User-defined relational tables (`mnemosyne-tables`) live as typed `tbl_<slug>` SQL tables for structured facts (payments, memberships, budgets, vacations, todos) with safe parameterized `JOIN`/`SUM`/`AsOfDate` queries and instant **Entity Dossiers**.
- **Atomic `ChangeSet` Capture.** `POST /v1/capture` routes text, voice transcripts, attachments, and passive connector payloads into a single `ChangeSet` (`needs_clarification`, `pending_review`, or `applied` for `auto_apply` owner-direct tables), with intra-bundle `$temp_ref` linking, verbatim source-quote verification, and 1-call `revert`.
- **Unified Triggers & Attention.** Prospective memory (`once`, `cron`, `deadline`, `data_date_relative`, `data_threshold`, `drift`, `context`) lives in `memory.turso`. Updating a table row atomically recomputes linked `data_date_relative` trigger dates; `context` triggers stay pull-only for `GET /v1/briefing`.
- **Privacy-Aware Routing & Owner Sensitivity.** Natural-language Q&A (`POST /v1/ask`), presets (`POST /v1/analyze`), capture (`POST /v1/capture`), tool-using conversations (`POST /v1/converse`), and audio transcription (`POST /v1/transcribe`) use 8 explicit, ordered model routes (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) with zero implicit cross-route fallback. Whenever sensitive records are read or `sensitive: true` is passed, Mnemosyne restricts selection to providers marked `allow_sensitive: true` by the owner (skipping untrusted embedders and returning `403` `sensitive_model_required` or raw data with `allow_raw_fallback: true` if none is eligible).

Clients reach it over a REST API (`/v1/*`), MCP Streamable HTTP (`/mcp`), `mnemosyne-cli`, `mnemosyne-web` (optional SPA + API pass-through), and `mnemosyne-telegram` (optional Telegram bot).

Step-by-step usage: [`docs/user-guide.md`](docs/user-guide.md). Design and connector specs: [`docs/architecture.md`](docs/architecture.md), [`docs/implementation-plan.md`](docs/implementation-plan.md), [`docs/connectors.md`](docs/connectors.md).

## Status

Milestones M1–M8 of the Mnemosyne v2 Personal World Model are complete: Turso-canonical `MemoryStore`, relational tables (`mnemosyne-tables`) and attachments, channel-agnostic `CapturePipeline` and atomic `ChangeSet`s, unified `Trigger`s and briefings, privacy-aware `ask`/`analyze`, Obsidian/CSV and JSON exports, updated CLI/Web/Telegram clients, documentation and NixOS VM verification, and explicit ordered model routes with owner-controlled `allow_sensitive` privacy routing. See [`docs/implementation-plan.md`](docs/implementation-plan.md) for details.

## Build

The toolchain comes from the Nix flake:

```bash
nix develop                     # Rust stable, clippy, rustfmt, cmake
cargo build --release           # target/release/mnemosyne-server, mnemosyne-cli, mnemosyne-web, mnemosyne-telegram
nix build                       # or: package them into ./result/bin
```

## Run

`mnemosyne-server` needs only a state directory and an address. Everything else is configuration it keeps in that directory and changes through its admin API: from the web UI, `mnemosyne-cli admin`, REST `/v1/admin`, or the MCP tool `administer`. There is no configuration file.

```bash
mnemosyne-server --state-dir /var/lib/mnemosyne --listen 127.0.0.1:8080   # or MNEMOSYNE_STATE_DIR, MNEMOSYNE_LISTEN
```

On first start the server writes the owner token to `<state-dir>/admin.token` (mode 0640) and initializes `memory.turso` and `config.turso`. Sign in with the token, then add models and delivery channels. If the token leaks or is lost, stop the server and run `mnemosyne-server --state-dir … reset-admin-token`; the old token stops working.

The state directory holds:

| Path | Contents |
|---|---|
| `memory.turso` | Single canonical ACID database: entries, aliases, field history, links, BM25 terms, embeddings, table schemas, `tbl_<slug>` tables, `table_refs`, `changesets`, `triggers`, `attention_events`, `delivery_attempts`, and `owner_preference` |
| `admin.token` | The owner token (mode 0640) |
| `config.turso` | Configuration revisions and encrypted secrets |
| `master.key` | AES-256-GCM key that seals stored secrets (mode 0600). Back it up with the rest; without it, stored secrets must be re-entered |
| `attachments/` | Content-addressed binary attachments (`<sha256[0..2]>/<sha256>.<ext>`) |
| `raw/` | Immutable content-addressed archive of captured/ingested raw sources (`<sha256[0..2]>/<sha256>`) |
| `notify.turso` | Legacy reminder settings and delivery log (`/v1/reminders`) |
| `jobs.turso` | Background ingest job queue (`/v1/ingest`) |

### What the owner configures

| Area | What it sets |
|---|---|
| Entry types | 11 seed types (`person`, `organization`, `project`, `place`, `asset` with `identifiable: true`; `decision`, `preference`, `concept`, `event`, `reference`, `sensitive`), all editable and removable. Each has an export folder, a description guiding extraction, `extractable`, `identifiable`, and `tracked_fields` (`track_history`, `match_key`) |
| Models | Providers reached through adapters (`openai-compatible` for hosted or local servers such as Ollama/llama.cpp, and `anthropic`) with an owner-controlled `allow_sensitive` flag, and ordered `ModelTarget` routes for 8 explicit tasks (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) with zero implicit cross-route fallback |
| Channels & schedule | Delivery channels (`log` to the server journal, `webhook` with an optional bearer token) and scheduler tick interval, max delivery attempts, and give-up age |
| General | The names the owner goes by in sources (so extraction marks owner statements `stated-by-owner`), custom instructions (`assistant`, `extraction`), and capture/ingest thresholds |

Every request is validated into checked newtypes and tagged enums with `deny_unknown_fields`, and every admin change is validated before a new revision is written and swapped into the live runtime without a restart.

## CLI

`mnemosyne-cli` talks to the REST API. Set `MNEMOSYNE_URL` (default `http://127.0.0.1:8080`) and `MNEMOSYNE_TOKEN` or `MNEMOSYNE_TOKEN_FILE` (the owner token); add `--json` for raw JSON responses.

```bash
mnemosyne-cli whoami
mnemosyne-cli create --type person --title "Aram Grigoryan" --alias Aram --field role=CTO
mnemosyne-cli get ent_01J...                  # or: mnemosyne-cli read ent_01J...
mnemosyne-cli search "dentist appointment"
mnemosyne-cli entity resolve "Aram"
mnemosyne-cli entity dossier ent_01J...
mnemosyne-cli entity merge --source ent_01A... --target ent_01B...

mnemosyne-cli table create --file expenses-schema.json
mnemosyne-cli table insert expenses --cell vendor="Spark Electric" --cell amount=148.75 --cell paid_on=2026-12-28
mnemosyne-cli table query --from expenses --limit 20

mnemosyne-cli attach put receipt.jpg
mnemosyne-cli capture --text "Paid Spark Electric $148.75 today" --source-kind cli
mnemosyne-cli changeset list --status pending_review
mnemosyne-cli changeset resolve chg_01J... --answer q_01=ent_01J...
mnemosyne-cli changeset commit chg_01J...
mnemosyne-cli changeset revert chg_01J...

mnemosyne-cli trigger create --file trigger.json
mnemosyne-cli trigger list
mnemosyne-cli brief --scope today
mnemosyne-cli ask "How much did we spend on renovation?"
mnemosyne-cli analyze --preset entity_dossier_brief --entity ent_01J...

mnemosyne-cli export obsidian ./obsidian-vault
mnemosyne-cli export json ./backup.json

mnemosyne-cli admin show
mnemosyne-cli admin apply '{"action": "set_owner_names", "names": ["Alice"]}'
```

## Web UI

`mnemosyne-web` is an optional static single-page app that proxies `/api/*` to `mnemosyne-server`, keeping no state or secrets of its own and enforcing a strict Content Security Policy (all untrusted text rendered via DOM text nodes).

```bash
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

Views: **Search**, **Tables** (filter/sort/inline-edit/totals/CSV), **Graph**, **ChangeSets** (grouped review, inline clarifications, 1-click Undo), **Briefing**, **Ask**, **Assistant**, **Capture**, **Ingest**, **Reminders**, **Settings**, **Admin**, and **Entity Dossier** pages.

## NixOS

The flake exports a module that runs `mnemosyne-server` as a hardened system service with its state in `/var/lib/mnemosyne`, and optionally `mnemosyne-web` and `mnemosyne-telegram`. Nix says only where the service runs; its configuration is made through the admin API.

```nix
{
  inputs.mnemosyne.url = "git+file:///path/to/mnemosyne";   # or a git remote

  # in a NixOS configuration:
  imports = [ inputs.mnemosyne.nixosModules.default ];
  services.mnemosyne = {
    enable = true;
    listenAddress = "127.0.0.1:8080";
    web.enable = true;                # http://127.0.0.1:8081
  };
  users.users.me.extraGroups = [ "mnemosyne" ];   # read /var/lib/mnemosyne/admin.token
}
```

`mnemosyne-cli` is installed with `MNEMOSYNE_URL` set. The service can write only under `/var/lib/mnemosyne` (and any `extraWritablePaths`). `nix build .#checks.x86_64-linux.vm` boots `mnemosyne`, `mnemosyne-web`, and `mnemosyne-telegram` in a NixOS VM and exercises the v2 workflow end-to-end.

## API

All endpoints except `/healthz` require `Authorization: Bearer <owner token>`.

| Group | Endpoints |
|---|---|
| Health & session | `GET /healthz`, `GET /v1/session` |
| Entries & entities | `POST /v1/entries`, `GET/PATCH/DELETE /v1/entries/{entry_id}`, `GET /v1/entities/resolve`, `POST /v1/entities/merge`, `GET /v1/entities/{entry_id}/history`, `GET /v1/entities/{entry_id}/dossier` |
| Relational tables | `GET/POST /v1/tables`, `GET/PATCH/DELETE /v1/tables/{slug}`, `POST /v1/tables/{slug}/rows`, `GET/PATCH/DELETE /v1/tables/{slug}/rows/{row_id}`, `POST /v1/tables/query` |
| Attachments | `POST /v1/attachments`, `GET /v1/attachments/{sha256}` |
| Capture & ChangeSets | `POST /v1/capture`, `GET /v1/changesets`, `GET /v1/changesets/{changeset_id}`, `POST /v1/changesets/{changeset_id}/{resolve,commit,reject,revert}` |
| Search, graph & Q&A | `POST /v1/search`, `GET /v1/graph`, `POST /v1/ask`, `POST /v1/analyze`, `POST /v1/converse` |
| Triggers, briefing & reminders | `GET/POST /v1/triggers`, `GET /v1/triggers/{trigger_id}`, `POST /v1/triggers/{trigger_id}/{done,snooze,dismiss}`, `GET /v1/briefing`, `GET/PUT /v1/notifications/preferences`, `GET/POST /v1/reminders`, `GET /v1/reminders/upcoming`, `POST /v1/reminders/upcoming/{id}/done`, `DELETE /v1/reminders/upcoming/{id}`, `POST /v1/reminders/{event_id}/{snooze,done}` |
| Ingest & transcribe | `POST /v1/ingest`, `POST /v1/ingest/file`, `POST /v1/transcribe`, `GET /v1/ingest/jobs`, `GET/DELETE /v1/ingest/jobs/{job_id}` |
| Export | `POST /v1/export/obsidian`, `POST /v1/export/json` |
| Admin | `GET /v1/admin`, `POST /v1/admin/actions`, `GET /v1/admin/history`, `GET /v1/admin/providers/{provider}/models` |

Every REST operation (except `/healthz`) has a matching MCP tool on `POST /mcp`, enforced by `crates/mnemosyne-server/src/parity.rs`.

## Repository layout

| Path | Contents |
|---|---|
| `crates/mnemosyne-core` | Pure domain types: checked newtypes, entry types & tracked fields, lifecycle, claim attribution, `ChangeSet`, `Trigger` primitives (zero I/O) |
| `crates/mnemosyne-tables` | Pure relational table schema, 12 column types, row validator, and parameterized `QuerySpec` SQL compiler (zero I/O) |
| `crates/mnemosyne-okf` | OKF Markdown + YAML frontmatter serializer/parser and `[[wikilink]]` parser/rewriter for interchange & Obsidian export |
| `crates/mnemosyne-store` | Turso-canonical `MemoryStore` (`memory.turso`), `AttachmentStore` (`attachments/`), `RawArchive` (`raw/`), BM25 + vector search, dynamic `tbl_<slug>` tables, `ChangeSet` undo log, triggers & briefing |
| `crates/mnemosyne-llm` | Explicit 8-route ordered model router (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) with `allow_sensitive` filtering, adapters (`openai-compatible`, `anthropic`), capture/query/synthesis prompts, shared assistant loop, test doubles |
| `crates/mnemosyne-ingest` | `CapturePipeline` (`ChangeSet` extraction, quote verification, entity disambiguation), file/PDF/DOCX/audio handling, secret scan, background ingest queue |
| `crates/mnemosyne-config` | Append-only configuration revisions and AES-256-GCM sealed secrets (`config.turso` + `master.key`) |
| `crates/mnemosyne-notify` | Unified `Trigger` evaluation & briefing math, `DeliveryChannel` (`log`, `webhook`), reminder planner & Turso log |
| `crates/mnemosyne-server` | `mnemosyne-server`: REST, MCP, owner token, admin API, live reconfiguration, scheduler, ask/analyze, Obsidian & JSON export |
| `crates/mnemosyne-cli` | `mnemosyne-cli` |
| `crates/mnemosyne-web` | `mnemosyne-web`: static SPA (`assets/`, no build step) and `/api/*` pass-through |
| `crates/mnemosyne-telegram` | `mnemosyne-telegram`: thin Telegram bot client with its own setup page/state and reminder push endpoint |
| `migrations/` | SQL migrations (`0001_memory_v2.sql`, `0005_configuration.sql`) |
| `deploy/` | Nix package, NixOS module (`mnemosyne.nix`), VM test (`vm-test.nix`), hermetic workspace check |
| `docs/` | Architecture, implementation plan, world-model plan, passive connector contract, user guide |

## Development

```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace'
git diff --check
nix flake check
```

Tests never call real model providers: they use `ScriptedChatModel`, `HashingEmbedder`, or loopback fake servers. Agents working in this repository should read [`AGENTS.md`](AGENTS.md) first.
