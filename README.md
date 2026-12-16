# Mnemosyne

An always-on memory and knowledge-sharing service, written in Rust.

Knowledge lives as [OKF](docs/architecture.md) Markdown files (YAML frontmatter) in git repositories, one per **space**. The service is the only writer of those repositories: every change goes through validation, access control and provenance, and lands as a git commit. Search runs on a Turso index that can be deleted and rebuilt from the files at any time.

- **Review first.** New knowledge — written by an agent, extracted from a chat log, or typed in the CLI — goes to a space's `inbox/` and becomes `active` only after review (`accept`, `edit`, `merge`, `reject`).
- **Provenance on every claim.** Entries record their sources, who said it, and whether it was stated or inferred by a model. Extracted items must quote their source verbatim.
- **Spaces are the security boundary.** Each space is its own repository; tokens are scoped to spaces and operations, and every decision is written to an audit log.
- **Commitments and reminders.** Entries of type `commitment` carry a `due` date, an optional `assignee` and a `completed` date; routines carry a repeating schedule (cron). You, or an agent working for you, can also set reminders: in 10 minutes, at a time, or on a schedule. One scheduler sends all of them in each user's own time zone, on time, through the channels they choose, with snooze and done (also as Telegram buttons).

Clients reach it over a REST API, over MCP (Streamable HTTP at `/mcp`) for AI agents, through `mnemosyne-cli`, and through `mnemosyne-web`, an optional web UI that runs as its own program.

How to set it up and use it, step by step: [`docs/user-guide.md`](docs/user-guide.md).

## Status

Milestones M0–M4 are complete: storage, index and search, access layer, ingestion and review, commitments and reminders. From later milestones, the web UI, configuration through the admin API (UI, REST, MCP, CLI), and the NixOS module with a VM test are done. Next is M5, a Telegram bot and a Telegram reminder channel. See [`docs/implementation-plan.md`](docs/implementation-plan.md) for the plan, what each milestone verified, and its known limits.

## Build

The toolchain comes from the Nix flake:

```bash
nix develop                     # Rust stable, clippy, rustfmt, git, cmake
cargo build --release           # target/release/mnemosyne-server, mnemosyne-cli, mnemosyne-web
nix build                       # or: package all three into ./result/bin
```

## Run

`mnemosyne-server` needs only a state directory and an address. Everything else is configuration it keeps in that directory and changes through its admin API: from the web UI, `mnemosyne-cli admin`, REST `/v1/admin` or the MCP tool `administer`. There is no configuration file.

```bash
mnemosyne-server --state-dir /var/lib/mnemosyne --listen 127.0.0.1:8080   # or MNEMOSYNE_STATE_DIR, MNEMOSYNE_LISTEN
```

On first start the server creates an `admin` user and writes its token to `<state-dir>/admin.token` (mode 0640). Sign in with it, then add spaces, people, tokens, models and reminder channels. Repositories already in `<state-dir>/spaces/` are adopted as spaces. If every admin token is lost, stop the server and run `mnemosyne-server --state-dir … reset-admin-token`.

The state directory holds:

| Path | Contents |
|---|---|
| `config.turso` | The configuration, as numbered revisions (who changed what, and why), and secrets such as model API keys, encrypted with `master.key` |
| `master.key` | The key that encrypts stored secrets (mode 0600). Back it up with the rest; without it, stored secrets must be entered again |
| `policy.turso` | People and agents, memberships, hashed tokens, and the audit log |
| `notify.turso` | Reminder preferences and the reminder and delivery log |
| `jobs.turso` | The ingest queue (background extraction jobs) |
| `index.turso` | The search index; a cache, rebuilt from the repositories when missing |
| `raw/` | Content-addressed archive of ingested sources |
| `spaces/<id>/` | One git repository per space (unless the admin gave a space another path) |

### What the admin configures

| Area | What it sets |
|---|---|
| Spaces | Id, repository path (default `spaces/<id>`), `private` (its text reaches only the `private_chat` and `private_embed` model routes), the names the owner goes by in sources. Removing a space ends access to it; the repository stays on disk |
| People | Users and agents (AI clients); which users are admins. Only users can be admins; the last admin cannot be removed |
| Roles | What each role may do inside a space. `owner` is built in; `editor`, `reader` and `agent-only` are defaults you may change, and you add your own |
| Memberships | Each person's role per space |
| Entry types | The types entries may have, all editable and removable (ten to start with). Each has a folder, a description that guides extraction, and options: `due_dates` (assignee, completion, reminders), `schedules` (a repeating reminder) and `extractable` |
| Tokens | Which operations a token allows, in which spaces (or all spaces the holder belongs to, including future ones). The secret is shown once; the server keeps only its hash |
| Models | Providers, each reached through an adapter (this build: `openai-compatible` for hosted or local servers such as Ollama and `anthropic`), and which models serve each route, in order with fallbacks (one for embeddings): `chat` and `embed` for ordinary spaces, `private_chat` and `private_embed` for private ones. The service uses only generic options (answer length, reasoning effort, vector size); each adapter maps them and declares what it takes, so a provider is one module to add or replace. Changing the embedder re-indexes every space |
| Reminders | Delivery channels (`log` to the server journal, `webhook` with an optional bearer token) and the scheduler: tick interval, delivery attempts, give-up age |
| General | The git identity for the service's commits, and the ingestion limits and similarity thresholds |

Every request is checked when it is read: identifiers, URLs, emails and numbers have types that only hold valid values, and each choice (a review decision, a token scope, an adapter, a channel kind) has its own shape, so combinations that cannot work are refused with a 400 naming the field. Every change is also checked before it is stored: a change that cannot be put to use (a provider without its API key, a webhook without a URL, a space path inside the service's own state) is refused and nothing is written. Accepted changes apply at once, without a restart, and are recorded as a new revision; two admins editing at once cannot overwrite each other.

A request must pass two checks: the token must allow the space and the operation, and the principal's role in that space (a role is data: a set of operations) must allow the operation. The operations are `search`, `read`, `list_commitments`, `write_inbox`, `review_inbox`, `update_commitment`, `manage_notifications` (a user's own reminder settings) and `administer` (admins only).
## CLI

`mnemosyne-cli` talks to the REST API. Set `MNEMOSYNE_URL` (default `http://127.0.0.1:8080`) and `MNEMOSYNE_TOKEN` or `MNEMOSYNE_TOKEN_FILE`; add `--json` for raw responses.

```bash
mnemosyne-cli search "dentist appointment" --space private
mnemosyne-cli read private people/bob.md

mnemosyne-cli remember --space private --type commitment \
  --title "Renew passport" --body "Before the March trip." --due 2027-02-01
mnemosyne-cli ingest --space private --format chat-json export.json --owner Alice

mnemosyne-cli inbox list private
mnemosyne-cli inbox accept private inbox/renew-passport.md
mnemosyne-cli inbox merge private inbox/bob-moved.md --into people/bob.md
mnemosyne-cli inbox reject private inbox/noise.md

mnemosyne-cli commitments                     # open ones, soonest due first
mnemosyne-cli complete private commitments/renew-passport.md
mnemosyne-cli complete private commitments/renew-passport.md --reopen

mnemosyne-cli notify show
mnemosyne-cli notify set --lead-days 7,1 --at 08:30 --timezone Europe/Berlin
mnemosyne-cli remind "Check the oven" --in 10m
mnemosyne-cli upcoming
mnemosyne-cli reminders
mnemosyne-cli whoami                          # your spaces, roles and permitted operations

# admins
mnemosyne-cli admin show                      # spaces, people, tokens, models, channels
mnemosyne-cli admin apply '{"action": "put_space", "space_id": "family"}'
mnemosyne-cli admin apply '{"action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["search", "read"]}'
mnemosyne-cli admin models local      # the models a provider offers
mnemosyne-cli admin history
mnemosyne-cli admin audit --denied
```

Entry types are `commitment`, `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept` and `sensitive`; any other type name is kept as a custom type.

## Web UI

`mnemosyne-web` is a separate, optional program. It serves a single-page app and passes the app's `/api/v1/*` calls through to `mnemosyne-server`, so the server needs no CORS and the browser talks to one origin:

```bash
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

Sign in with a token (the first one is `admin.token`). The app shows only what that token and your roles allow: search and read entries (Markdown with wikilinks and backlinks, also across spaces as `[[space/path]]` for people who can read both), explore them as an Obsidian-style knowledge graph (whole, or around one entry), review the inbox (accept, edit, merge, reject, with source quotes and conflicts), list and complete commitments, propose entries, ingest text or files, see your reminders, and change your reminder settings. Every list comes in pages. Admins also get an Administration section with a tab for each area above, plus the configuration history and the audit log. The token stays in the browser tab (or in local storage if you tick "keep me signed in"); `mnemosyne-web` keeps no state and holds no secrets. Pages carry a strict content security policy, and entry text is never inserted as HTML.

`mnemosyne-web` takes `--timeout-seconds` (300; ingestion waits for the model) and `--max-body-bytes` (8 MiB). Each flag can also be set from the environment: `MNEMOSYNE_WEB_LISTEN`, `MNEMOSYNE_URL`, `MNEMOSYNE_WEB_TIMEOUT_SECONDS` and `MNEMOSYNE_WEB_MAX_BODY_BYTES`.

## NixOS

The flake exports a module that runs `mnemosyne-server` as a hardened system service with its state in `/var/lib/mnemosyne`, and optionally `mnemosyne-web`. Nix says only where the service runs; its configuration is made through the admin API.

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

`mnemosyne-cli` is installed with `MNEMOSYNE_URL` set. The service can write only under `/var/lib/mnemosyne`; list other directories for space repositories in `extraWritablePaths`. `nix build .#checks.x86_64-linux.vm` boots both services in a VM and configures them entirely through the admin API.
## API

All endpoints except `/healthz` need `Authorization: Bearer <token>`.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/healthz` | Liveness |
| `GET` | `/v1/session` | The caller: principal, spaces with role, permitted operations |
| `POST` | `/v1/search` | Hybrid (BM25 + vector) search across authorized spaces |
| `GET` | `/v1/spaces/{space}/entries/{path}` | Read an entry and its link neighborhood |
| `GET` `POST` | `/v1/spaces/{space}/inbox` | List the inbox; propose an entry |
| `POST` | `/v1/spaces/{space}/inbox/review` | `accept`, `edit`, `merge` or `reject` a proposal |
| `POST` | `/v1/spaces/{space}/inbox/merge-draft` | The chat model's draft of a merged text; changes nothing |
| `POST` | `/v1/spaces/{space}/ingest` | Queue a source for extraction into the inbox (202, a job) |
| `GET` | `/v1/ingest/jobs`, `/v1/ingest/jobs/{id}` | Your ingest jobs and their progress; `DELETE` cancels |
| `GET` | `/v1/commitments`, `/v1/spaces/{space}/commitments` | List commitments |
| `POST` | `/v1/spaces/{space}/commitments/complete` | Mark a commitment done, or reopen it |
| `GET` `PUT` | `/v1/notifications/preferences` | The caller's reminder settings |
| `GET` | `/v1/reminders` | The caller's reminders and how they were delivered |
| `GET` | `/v1/admin` | Admins: configuration, people, memberships, tokens (never secrets) |
| `POST` | `/v1/admin/actions` | Admins: one change, such as `{"action": "put_space", "space_id": "family"}` |
| `GET` | `/v1/admin/providers/{provider}/models` | Admins: the models a provider offers, to pick one for a task |
| `GET` | `/v1/admin/history`, `/v1/admin/audit` | Admins: configuration revisions; the audit log |

The MCP endpoint `/mcp` serves the tools `search`, `read`, `remember`, `ingest`, `list_commitments`, `complete_commitment`, `review_inbox`, `whoami`, `reminder_settings` and `list_reminders`, and for admins `admin_overview`, `administer`, `provider_models`, `admin_history` and `audit_log`, with the same tokens and checks. Every REST function has an MCP tool and the other way round (only `/healthz` is REST-only); a test in `crates/mnemosyne-server/src/parity.rs` fails when a route is added without its counterpart.

The admin actions are `put_space`, `remove_space`, `rename_space`, `move_entries`, `put_principal`, `remove_principal`, `put_role`, `remove_role`, `set_membership`, `remove_membership`, `issue_token`, `revoke_token`, `put_entry_type`, `remove_entry_type`, `put_model_provider`, `remove_model_provider`, `route_task`, `put_channel`, `remove_channel`, `set_reminder_schedule`, `set_ingest_settings` and `set_committer`; the MCP `administer` tool describes the fields of each. Secrets go in as `"api_key": {"set": "..."}` (or `"clear"`) and never come back out.

## Repository layout

| Path | Contents |
|---|---|
| `crates/mnemosyne-core` | Domain types: spaces, entry kinds, lifecycle, claim attribution (no I/O) |
| `crates/mnemosyne-okf` | Parse and render OKF Markdown, wikilinks; unknown frontmatter keys survive a round trip |
| `crates/mnemosyne-store` | Git-backed spaces: batch commits, archive, `hard_forget`, raw source archive |
| `crates/mnemosyne-index` | Turso index: full-text, vectors, link graph, rebuilds |
| `crates/mnemosyne-llm` | Routes each model task to a provider (OpenAI-compatible, Anthropic); `HashingEmbedder` and `ScriptedChatModel` are test doubles |
| `crates/mnemosyne-ingest` | Ingestion pipeline: secret scan, extraction with verified quotes, dedupe, conflict check |
| `crates/mnemosyne-policy` | Tokens, roles, authorization, audit log |
| `crates/mnemosyne-config` | Versioned configuration revisions and secrets sealed with the master key (`config.turso`) |
| `crates/mnemosyne-notify` | Reminder planner, reminder and delivery log, delivery channels, preferences |
| `crates/mnemosyne-server` | `mnemosyne-server`: REST, MCP, admin API, live reconfiguration, reminder scheduler |
| `crates/mnemosyne-cli` | `mnemosyne-cli` |
| `crates/mnemosyne-web` | `mnemosyne-web`: the web UI (static app in `assets/`, no build step) and its API pass-through |
| `migrations/` | SQL migrations for the Turso databases |
| `deploy/` | Nix package, NixOS module (`mnemosyne.nix`), VM test, hermetic workspace check |
| `docs/` | Architecture and implementation plan |

## Development

```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
nix flake check
```

Tests never call real model providers: they use scripted models, the hashing test embedder, or loopback fake servers. Agents working in this repository should read [`AGENTS.md`](AGENTS.md) first.
