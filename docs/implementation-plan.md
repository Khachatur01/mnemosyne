# Memory Service: Implementation Plan

Builds on [`docs/architecture.md`](architecture.md).

## 1. Repository layout (Cargo workspace)
| Crate | Purpose |
|---|---|
| `memory-core` | Domain types (entry kind, space id, claim attribution), lifecycle state machine, no I/O |
| `memory-okf` | OKF parse and write (Markdown + YAML frontmatter), link extraction, validation |
| `memory-store` | Git-backed space repos (single writer, batch commits, archive, `hard_forget`), `RawArchive` |
| `memory-index` | Turso index: BM25 full-text, vectors, link graph, watermarks, behind `IndexStorage` |
| `memory-llm` | Model router: task to provider mapping from config (Anthropic, OpenAI-compatible, local hashing embedder), embeddings, extraction and conflict-check prompts |
| `memory-ingest` | Pipeline: normalize, extract, verify quotes, dedupe, conflict check, inbox. Connector trait |
| `memory-policy` | Tokens (hashed, scoped, revocable; per space or all spaces), users and agents, admins, roles, audit log |
| `memory-config` | Configuration as append-only revisions checked against their base, and secrets sealed with AES-256-GCM under a master key file (`config.turso`) |
| `memory-notify` | Reminder planner (lead days, due date, overdue repeats, per-user timezone), channel-agnostic reminder events, Turso event + delivery log, `DeliveryChannel` trait (log, webhook), per-user preferences |
| `memory-server` | Binary: REST, MCP (HTTP), reminder scheduler, config loading |
| `memory-cli` | CLI client over REST |
| `memory-web` | Optional web UI as its own binary: static single-page app (no build step) and a pass-through to the REST API |

## 2. Milestones

- **M0 — Foundations (Complete):** workspace, hermetic `nix flake check`, `memory-core`, `memory-okf` with property tests, `memory-store` with batch commits, `RawArchive`, and `hard_forget` git history/ODB erasure.
- **M1 — Index and search (Complete):** Turso migrations (`migrations/0001_initial_index.sql`), `rebuild_space`, BM25 + vector hybrid ranking with lifecycle & `stale_after` weighting, wikilink/backlink neighborhood queries, delete-and-rebuild determinism benchmark.
- **M2 — Access layer (Complete):**
  - Token auth (hashed, scoped, revocable), space ACL, Turso-backed audit log (`memory-policy`, `migrations/0002_policy_and_audit.sql`).
  - REST API: search, read, write to inbox, review inbox, list commitments (`memory-server`).
  - MCP over HTTP exposing: `search`, `read`, `remember`, `list_commitments`, `review_inbox`.
  - CLI over REST (`memory-cli`) + `deploy/package.nix`.
  - *Verified:* negative cross-space ACL tests on every REST endpoint and MCP tool, plus end-to-end MCP Streamable HTTP & disposable index rebuild integration tests.
- **M3 — Ingestion and review (Complete):**
  - `memory-llm`: per-task routes (`extract`, `embed`, `summarize`, `sensitive`, `conflict_check`) to providers: Anthropic Messages API (structured JSON output, server-side refusal fallback), any OpenAI-compatible server (OpenAI, Ollama, vLLM, llama.cpp), and an offline feature-hashing embedder. Bounded retries for 408/429/5xx. `sensitive` never falls back to another route.
  - `memory-ingest`: raw payload -> secret scan -> normalize (text, Markdown, chat-JSON transcripts) -> content-addressed `RawArchive` -> paragraph-aware parts -> extraction with nonce-fenced source text -> each item validated (type, dates, confidence) and kept only if a quote occurs verbatim in its part -> attribution corrected from the quoted speaker and the space's `owner_names` -> exact content-hash dedupe (including archived rejections) -> embedding dedupe -> conflict judge that may only name offered entries (`duplicate` / `refines` / `contradicts`) -> one inbox commit per source. Re-ingesting a payload already cited by entries is a no-op.
  - Review: `accept` (a proposal with `conflicts_with` makes both entries `contested`, cross-linked by `contested_by`), `edit` (stays in the inbox), `merge` (appends to an existing entry, unions sources and quotes, archives the proposal with `merged_into`), `reject`.
  - REST `POST /v1/spaces/{space}/ingest`, MCP `ingest` tool, `remember` now dedupes and marks conflicts (`outcome: proposed | duplicate`), CLI `ingest` and `inbox edit/merge`.
  - Config: `raw_archive_path` (refused inside a space repo), `[llm]`, `[ingest]` thresholds, per-space `sensitive` and `owner_names`.
  - *Verified:* provider wire formats against loopback fake servers, pipeline against a real git space + Turso index with scripted models, REST/MCP flows end to end, cross-space denial for `ingest` and `merge`.
  - *Known limits:* ingestion runs inside the request (no job queue yet); changing the `embed` model does not trigger an index rebuild (delete `index.turso` to rebuild); the `embed` route sees text from every space, so use a local embedder when any space is sensitive.
- **M4 — Commitments and reminders (Complete):**
  - Commitments: `due` (from extraction or review), optional `assignee` (principal id or display name; only they are reminded), `completed` date. REST `POST /v1/spaces/{space}/commitments/complete` (also `reopen`), MCP `complete_commitment`, CLI `complete`; `list_commitments` hides done ones unless `include_completed`. New operation `update_commitment` (owner, editor).
  - `memory-notify`: a pure planner turns an open commitment and a user's preference into at most one `ReminderEvent` per tick: slots are lead days before the due date, the due date, then overdue repeats up to a horizon; each opens at `deliver_at` in the user's IANA timezone, and the latest ready slot wins (after downtime, one catch-up reminder, not a backlog). Event ids hash recipient, entry, due date and slot, so each reminder is recorded once; moving the due date starts a new series.
  - Delivery: `DeliveryChannel` trait (`log` to the journal, `webhook` POSTing JSON with an optional bearer token; Telegram comes in M5). Per-channel attempts are logged in their own Turso file (`[notify] db_path`, migration `0003_reminders.sql`); failures retry on later ticks until `max_attempts`, and reminders older than `max_delivery_age_hours` are abandoned.
  - Preferences per user (lead days, due-date and overdue reminders, delivery time, timezone, channels, spaces): seeded from `[[notify.preferences]]`, overridden by the user through REST `GET/PUT /v1/notifications/preferences` or CLI `notify show/set` (a user's own setting survives restarts and config changes). Users without one get no reminders. New token scope `manage_notifications`, granted only to user principals (`authorize_personal`, audited).
  - Scheduler: a tokio task in `memory-server` ticks every `tick_seconds`; each tick re-checks that the recipient is a user with a membership that may list commitments, so revoking access stops reminders. `GET /v1/reminders` (CLI `reminders`) lists the caller's reminders with delivery outcomes, filtered by current token scope and membership.
  - *Verified:* planner unit tests (slot boundaries, timezones, overdue horizon), store/delivery tests (fire-once, retry, abandon, config vs user preference, forget), webhook against a loopback server, and end-to-end server ticks with recording channels (assignee, inbox and completed commitments skipped, revocation hides and stops reminders, cross-space denial for `complete`).
  - *Known limits:* each tick reads every commitment from the space repositories (fine at personal scale); `forget_entry` exists in the notify store but no hard-forget endpoint calls it yet; reminders are sent in the scheduler task, so a slow webhook delays that tick.
- **M5 — Telegram:** bot adapter (inbound capture & inbox review, explicit user link step) + history connector.
- **M6 — Deploy to the ephen VPS:** NixOS module (`deploy/memory.nix`) and VM test (`deploy/vm-test.nix`) are done; the module runs on a local workstation. Remaining: `infrastructure` wiring behind Caddy, encrypted backups, rate limiting.
- **Configuration through the API (done, outside the milestone plan):** the server starts from `--state-dir` and `--listen` only. Spaces, models, reminder channels and schedule, ingest thresholds and the git identity are one settings document stored as revisions in `config.turso` (who, when, why; concurrent edits conflict instead of overwriting); API keys and webhook tokens are sealed with `master.key`. Principals (with an admin flag), memberships and tokens stay in `policy.turso`. One typed `AdminAction` set serves REST (`/v1/admin`, `/v1/admin/actions`, history, audit), MCP (`admin_overview`, `administer`, `admin_history`, `audit_log`), `memory-cli admin` and the web UI. Each change is validated and its runtime (repositories, models, channels, index for new spaces or a new embedder) built before the revision is committed, then swapped in without a restart; the scheduler wakes on changes. First start creates `admin` and writes `admin.token` (0640); `reset-admin-token` recovers; repositories in `spaces/` are adopted. Guard rails: the last admin stays, admins cannot remove themselves or revoke the token in use, agents cannot be admins, space paths stay clear of the state. *Verified:* policy and config store tests (migration on an existing file, sealing, conflicts), an end-to-end admin test on an empty state directory (including restart and recovery), a browser run of every admin tab, and the VM test configuring everything through the CLI under systemd hardening.
- **M7 — Chat history imports and web UI:** Claude/ChatGPT/Gemini/coding-agent importers; PWA. The web UI (`memory-web`) is done: an Administration section for admins; search, entry reading with wikilinks and backlinks, inbox review (accept, edit, merge, reject), commitments, remember, ingest, reminders and reminder settings, gated by `GET /v1/session`. *Verified:* proxy tests against a real server (CSP, token pass-through, path, method and size limits, unreachable server), and a headless-browser run of every view (light, dark, mobile width).
- **M8 — Lifecycle and multi-user hardening:** `stale_after` sweeps, conflict resolution flow, private-to-shared promotion, auto-accept rules, Google Calendar & Gmail pollers.
