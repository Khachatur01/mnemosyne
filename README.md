# Mnemosyne

An always-on personal memory service, written in Rust.

Knowledge lives as [OKF](docs/architecture.md) Markdown files (YAML frontmatter) in one git repository, the **vault**. The service is the only writer of that repository: every change goes through validation and provenance, and lands as a git commit. Search runs on a Turso index that can be deleted and rebuilt from the files at any time.

- **One owner.** The service serves one person. Every client presents the owner token from `<state-dir>/admin.token`; it may do everything, and any other request is refused.
- **Review first.** New knowledge — written by an agent, extracted from a chat log, or typed in the CLI — goes to the vault's `inbox/` and becomes `active` only after review (`accept`, `edit`, `merge`, `reject`).
- **Provenance on every claim.** Entries record their sources, who said it, and whether it was stated or inferred by a model. Extracted items must quote their source verbatim.
- **Commitments and reminders.** Entries of type `commitment` carry a `due` date and a `completed` date; routines carry a repeating schedule (cron). You, or an agent with the token, can also set reminders: in 10 minutes, at a time, or on a schedule. One scheduler sends all of them in your time zone, on time, through the channels you choose, with snooze and done (also as Telegram buttons).

Clients reach it over a REST API, over MCP (Streamable HTTP at `/mcp`) for AI agents, through `mnemosyne-cli`, through `mnemosyne-web`, an optional web UI that runs as its own program, and through `mnemosyne-telegram`, an optional Telegram bot.

How to set it up and use it, step by step: [`docs/user-guide.md`](docs/user-guide.md).

## Status

Milestones M0–M4 are complete: storage, index and search, access layer, ingestion and review, reminders (commitments then; deadlines are reminders now). From later milestones, the web UI, configuration through the admin API (UI, REST, MCP, CLI), the NixOS module with a VM test, and a first Telegram bot are done. The service has since become single-user: one owner token and one vault. See [`docs/implementation-plan.md`](docs/implementation-plan.md) for the plan, what each milestone verified, and its known limits.

## Build

The toolchain comes from the Nix flake:

```bash
nix develop                     # Rust stable, clippy, rustfmt, git, cmake
cargo build --release           # target/release/mnemosyne-server, mnemosyne-cli, mnemosyne-web, mnemosyne-telegram
nix build                       # or: package them into ./result/bin
```

## Run

`mnemosyne-server` needs only a state directory and an address. Everything else is configuration it keeps in that directory and changes through its admin API: from the web UI, `mnemosyne-cli admin`, REST `/v1/admin` or the MCP tool `administer`. There is no configuration file.

```bash
mnemosyne-server --state-dir /var/lib/mnemosyne --listen 127.0.0.1:8080   # or MNEMOSYNE_STATE_DIR, MNEMOSYNE_LISTEN
```

On first start the server writes the owner token to `<state-dir>/admin.token` (mode 0640) and creates the vault. Sign in with the token, then add models and reminder channels. If the token leaks or is lost, stop the server and run `mnemosyne-server --state-dir … reset-admin-token`; the old token stops working. A state directory from an earlier multi-space build is upgraded at start (see the user guide).

The state directory holds:

| Path | Contents |
|---|---|
| `vault/` | The git repository: `index.md`, entries under `entries/<type folder>/`, proposals in `inbox/`, archived entries and rejected proposals in `archive/` |
| `admin.token` | The owner token (mode 0640) |
| `config.turso` | The configuration, as numbered revisions (what changed, and why), and secrets such as model API keys, encrypted with `master.key` |
| `master.key` | The key that encrypts stored secrets (mode 0600). Back it up with the rest; without it, stored secrets must be entered again |
| `notify.turso` | The reminder settings, the reminder and delivery log |
| `jobs.turso` | The ingest queue (background extraction jobs) |
| `index.turso` | The search index; a cache, rebuilt from the vault when missing |
| `raw/` | Content-addressed archive of ingested sources |

### What the owner configures

| Area | What it sets |
|---|---|
| Entry types | The types entries may have, all editable and removable (ten to start with). Each has a folder, a description that guides extraction, and one option, `extractable`. Types carry no behaviour: dates and schedules are reminders |
| Models | Providers, each reached through an adapter (this build: `openai-compatible` for hosted or local servers such as Ollama and `anthropic`), and which models serve each route, in order with fallbacks (one for embeddings): `chat`, `agent` (the assistant; empty uses `chat`) and `embed`. The service uses only generic options (answer length, reasoning effort, vector size); each adapter maps them and declares what it takes, so a provider is one module to add or replace. Changing the embedder re-indexes the vault |
| Reminders | Delivery channels (`log` to the server journal, `webhook` with an optional bearer token) and the scheduler: tick interval, delivery attempts, give-up age |
| General | The names the owner goes by in sources (so extraction knows who "I" is), the git identity for the service's commits, and the ingestion limits and similarity thresholds |

Every request is checked when it is read: identifiers, URLs, emails and numbers have types that only hold valid values, and each choice (a review decision, an adapter, a channel kind) has its own shape, so combinations that cannot work are refused with a 400 naming the field. Every change is also checked before it is stored: a change that cannot be put to use (a provider without its API key, a webhook without a URL) is refused and nothing is written. Accepted changes apply at once, without a restart, and are recorded as a new revision; two edits at once cannot overwrite each other.

## CLI

`mnemosyne-cli` talks to the REST API. Set `MNEMOSYNE_URL` (default `http://127.0.0.1:8080`) and `MNEMOSYNE_TOKEN` or `MNEMOSYNE_TOKEN_FILE` (the owner token); add `--json` for raw responses.

```bash
mnemosyne-cli search "dentist appointment"
mnemosyne-cli read entries/people/bob.md
mnemosyne-cli chat "What did I promise Bob?"
mnemosyne-cli edit entries/people/bob.md --title "Bob Lee" --extra team=firmware
mnemosyne-cli mv entries/people/bob.md entries/people/bob-lee.md
mnemosyne-cli rm entries/people/bob-lee.md

mnemosyne-cli remember --type commitment \
  --title "Renew passport" --body "Before the March trip." --due 2027-02-01
mnemosyne-cli ingest --format chat-json export.json --owner Alice

mnemosyne-cli inbox list
mnemosyne-cli inbox accept inbox/renew-passport.md
mnemosyne-cli inbox merge inbox/bob-moved.md --into entries/people/bob.md
mnemosyne-cli inbox reject inbox/noise.md

mnemosyne-cli remind "Renew passport" --due 2027-02-01   # a deadline
mnemosyne-cli upcoming --link entries/commitments/renew-passport.md
mnemosyne-cli finish 1f3a9c2e7b6d4a10                    # done: no more notices

mnemosyne-cli notify show
mnemosyne-cli notify set --lead-days 7,1 --at 08:30 --timezone Europe/Berlin
mnemosyne-cli remind "Check the oven" --in 10m
mnemosyne-cli upcoming
mnemosyne-cli reminders
mnemosyne-cli whoami                          # checks the token; reminders and entry types on offer

mnemosyne-cli admin show                      # owner names, models, entry types, reminders, committer
mnemosyne-cli admin apply '{"action": "set_owner_names", "names": ["Alice"]}'
mnemosyne-cli admin models local              # the models a provider offers
mnemosyne-cli admin history
```

Entry types start as `commitment`, `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept`, `sensitive` and `routine`; the owner may change, remove or add any.

## Web UI

`mnemosyne-web` is a separate, optional program. It serves a single-page app and passes the app's `/api/v1/*` calls through to `mnemosyne-server`, so the server needs no CORS and the browser talks to one origin:

```bash
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

Sign in with the owner token (`admin.token`). Search and read entries (Markdown with wikilinks and backlinks), explore them as an Obsidian-style knowledge graph (whole, or around one entry), review the inbox (accept, edit, merge, reject, with source quotes and conflicts), set and finish reminders and deadlines (on the Reminders page or an entry's page), propose entries, ingest text or files, change your reminder settings, and link a Telegram chat. Every list comes in pages. An Administration section has tabs for entry types, models, reminders, general settings and the configuration history. The token stays in the browser tab (or in local storage if you tick "keep me signed in"); `mnemosyne-web` keeps no state and holds no secrets. Pages carry a strict content security policy, and entry text is never inserted as HTML.

`mnemosyne-web` takes `--timeout-seconds` (300; ingestion waits for the model) and `--max-body-bytes` (8 MiB). Each flag can also be set from the environment: `MNEMOSYNE_WEB_LISTEN`, `MNEMOSYNE_URL`, `MNEMOSYNE_WEB_TIMEOUT_SECONDS` and `MNEMOSYNE_WEB_MAX_BODY_BYTES`.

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

`mnemosyne-cli` is installed with `MNEMOSYNE_URL` set. The service can write only under `/var/lib/mnemosyne` (and any `extraWritablePaths`); the vault is `/var/lib/mnemosyne/vault`. `nix build .#checks.x86_64-linux.vm` boots the services in a VM and configures them entirely through the admin API.
## API

All endpoints except `/healthz` need `Authorization: Bearer <owner token>`.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/healthz` | Liveness |
| `GET` | `/v1/session` | Checks the token: whether reminders are available, the entry types |
| `POST` | `/v1/converse` | The assistant's answer to a conversation: it searches, reads, proposes to the inbox, sets reminders and reviews the inbox when asked |
| `POST` | `/v1/search` | Hybrid (BM25 + vector) search |
| `GET` | `/v1/entries/{path}` | Read an entry and its link neighborhood |
| `PATCH` | `/v1/entries/{path}` | Change any field, the status or the path (links to it follow) |
| `DELETE` | `/v1/entries/{path}` | Delete an entry |
| `GET` `POST` | `/v1/inbox` | List the inbox; propose an entry |
| `POST` | `/v1/inbox/review` | `accept`, `edit`, `merge` or `reject` a proposal |
| `POST` | `/v1/inbox/merge-draft` | The chat model's draft of a merged text; changes nothing |
| `POST` | `/v1/ingest` | Queue a source for extraction into the inbox (202, a job) |
| `GET` | `/v1/ingest/jobs`, `/v1/ingest/jobs/{id}` | Ingest jobs and their progress; `DELETE` cancels |
| `GET` | `/v1/graph` | Entries and the wikilinks between them |
| `GET` `PUT` | `/v1/notifications/preferences` | Reminder settings |
| `GET` `POST` | `/v1/reminders` | Sent reminders and how they were delivered; set a reminder (`in`, `at`, `cron` or a deadline `due`) |
| `GET` | `/v1/reminders/upcoming` | Reminders and deadlines to come (`?link=` for one entry's); `POST /v1/reminders/upcoming/{id}/done` finishes one, `DELETE` cancels it |
| `POST` | `/v1/reminders/{event_id}/snooze`, `/v1/reminders/{event_id}/done` | Snooze or finish a sent reminder |
| `GET` | `/v1/admin` | Configuration (never secrets) |
| `POST` | `/v1/admin/actions` | One change, such as `{"action": "set_owner_names", "names": ["Alice"]}` |
| `GET` | `/v1/admin/providers/{provider}/models` | The models a provider offers, to pick one for a task |
| `GET` | `/v1/admin/history` | Configuration revisions |

The MCP endpoint `/mcp` serves the tools `converse`, `search`, `read`, `update_entry`, `delete_entry`, `remember`, `ingest`, `ingest_file`, `transcribe`, `ingest_jobs`, `ingest_job`, `cancel_ingest_job`, `graph`, `review_inbox`, `whoami`, `reminder_settings`, `list_reminders`, `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `finish_reminder`, `snooze_reminder`, `reminder_done`, `admin_overview`, `administer`, `provider_models` and `admin_history`, with the same token. Every REST function has an MCP tool and the other way round (only `/healthz` is REST-only); a test in `crates/mnemosyne-server/src/parity.rs` fails when a route is added without its counterpart.

The admin actions are `put_model_provider`, `remove_model_provider`, `route_task`, `put_channel`, `remove_channel`, `set_reminder_schedule`, `set_ingest_settings`, `set_committer`, `set_owner_names`, `put_entry_type` and `remove_entry_type`; the MCP `administer` tool describes the fields of each. Secrets go in as `"api_key": {"set": "..."}` (or `"clear"`) and never come back out.

## Repository layout

| Path | Contents |
|---|---|
| `crates/mnemosyne-core` | Domain types: entry kinds, lifecycle, claim attribution (no I/O) |
| `crates/mnemosyne-okf` | Parse and render OKF Markdown, wikilinks; unknown frontmatter keys survive a round trip |
| `crates/mnemosyne-store` | The git-backed vault: batch commits, archive, `hard_forget`, raw source archive |
| `crates/mnemosyne-index` | Turso index: full-text, vectors, link graph, rebuilds |
| `crates/mnemosyne-llm` | Routes each model task to a provider (OpenAI-compatible, Anthropic); `HashingEmbedder` and `ScriptedChatModel` are test doubles |
| `crates/mnemosyne-ingest` | Ingestion pipeline: secret scan, extraction with verified quotes, dedupe, conflict check |
| `crates/mnemosyne-config` | Versioned configuration revisions and secrets sealed with the master key (`config.turso`) |
| `crates/mnemosyne-notify` | Reminder planner, reminder and delivery log, delivery channels, the owner's preference |
| `crates/mnemosyne-server` | `mnemosyne-server`: REST, MCP, owner token, admin API, live reconfiguration, reminder scheduler |
| `crates/mnemosyne-cli` | `mnemosyne-cli` |
| `crates/mnemosyne-web` | `mnemosyne-web`: the web UI (static app in `assets/`, no build step) and its API pass-through |
| `crates/mnemosyne-telegram` | `mnemosyne-telegram`: the Telegram bot, a REST client with its own page and API (token, pairing, settings) that also receives reminder pushes |
| `migrations/` | SQL migrations for the Turso databases |
| `deploy/` | Nix package, NixOS module (`mnemosyne.nix`), VM test, hermetic workspace check |
| `docs/` | Architecture, implementation plan, user guide |

## Development

```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
nix flake check
```

Tests never call real model providers: they use scripted models, the hashing test embedder, or loopback fake servers. Agents working in this repository should read [`AGENTS.md`](AGENTS.md) first.
