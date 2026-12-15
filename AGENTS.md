# Mnemosyne agent guide

Entry point for agents working in this repository.

## Project at a glance
- An always-on memory and knowledge-sharing service (Rust). Knowledge lives as OKF Markdown files (YAML frontmatter) in git repositories, one per space, **outside this project**; by default under the state directory (`<state-dir>/spaces/<id>`).
- The service is the only writer of those repositories. The index (Turso) is a rebuildable cache.
- The server takes only `--state-dir` and `--listen`. State that is not a cache lives in Turso files there, apart from the index: configuration revisions and sealed secrets (`config.turso` + `master.key`), access and audit (`policy.turso`), reminders (`notify.turso`).
- Design documents: [`docs/architecture.md`](docs/architecture.md) and [`docs/implementation-plan.md`](docs/implementation-plan.md). Usage: [`docs/user-guide.md`](docs/user-guide.md) (keep it in step with user-visible changes).

## Constraints
- Rust edition 2024, resolver 3. Descriptive names; no one-letter identifiers except tiny loop indices.
- `mnemosyne-core` and `mnemosyne-okf` do no I/O beyond what their names say; keep framework code out of them.
- Reading OKF is permissive: unknown frontmatter keys must survive a round trip.
- Never write outside a space root: entry paths go through `EntryPath`.
- Model output is untrusted: source text is fenced with a nonce, extracted items need a verbatim quote, and the conflict judge may only name entries it was offered.
- Make invalid states unrepresentable: request types parse into checked values (`mnemosyne_core::checked`-style newtypes, `EntryPath`, `Fraction`, `NonZero*`, `LeadDays`) and into one enum variant per choice, with `deny_unknown_fields`; cross-field rules live in `TryFrom` from a wire struct. Only rules that need other state (does that provider exist?) are checked when the action runs. The web UI mirrors this: fixed choices instead of free text, irrelevant fields hidden, refusable actions disabled with a reason.
- No vendor concepts outside adapters: the core speaks generic terms (chat, embeddings, `max_output_tokens`, `reasoning_effort`, `dimensions`); each model provider is an `Adapter` in `mnemosyne-llm` that describes itself (`AdapterDescriptor`) and maps those terms. Delivery channels follow the same idea (`DeliveryChannel`).
- Tests never call real model providers: use `ScriptedChatModel`, `HashingEmbedder` (test doubles, not providers), or a loopback fake server; tests that configure models through the admin API point an `openai-compatible` provider at a loopback fake.
- Reminders reach only users who can still read the space: the scheduler re-checks membership each tick, and the reminder feed re-checks token scope. Every kind of reminder (commitments, entry schedules, set reminders) goes through the same event log; an event's id is derived from what it is about, so it is recorded once.
- Configuration has no file and no Nix options: it changes only through the admin API (`AdminAction`, REST `/v1/admin/actions`, MCP `administer`, `mnemosyne-cli admin`), each change through `MnemosyneService::reconfigure`, which validates and builds the new runtime before committing a revision. Only user principals marked admin, with `administer` in scope, pass. Secrets never leave the server once stored. `ServerConfig` (TOML) remains only as a seed for tests and embedding.
- REST and MCP offer the same functions through the same `MnemosyneService` calls. A new REST route needs its MCP tool (and the other way round) in `crates/mnemosyne-server/src/parity.rs`, whose test reads the routes from `rest.rs`; give the CLI and web UI the option too.

## Status
- M0 complete: `mnemosyne-core` (lifecycle, spaces, claim attribution, entry kinds), `mnemosyne-okf` (permissive parse/render, property tests, wikilinks), `mnemosyne-store` (git-backed space, batch commits, archive, `hard_forget` history + ODB rewrite, external `RawArchive`), and hermetic `nix flake check` (`deploy/workspace-check.nix`).
- M1 complete: `mnemosyne-index` backed by embedded `turso` (`TursoIndex` behind `IndexStorage`), explicit SQL migrations (`migrations/0001_initial_index.sql`), space rebuilds with git revision watermarks, BM25 + dense vector hybrid search with lifecycle & `stale_after` freshness weighting, and wikilink/backlink graph queries.
- M2 complete: `mnemosyne-policy` (hashed/scoped/revocable tokens, space roles `owner`/`editor`/`reader`/`agent-only`, Turso audit log in `migrations/0002_policy_and_audit.sql`), `mnemosyne-server` (REST API + MCP Streamable HTTP over `/mcp`), `mnemosyne-cli` (REST client & CLI), and `deploy/package.nix`.
- M3 complete: `mnemosyne-llm` (task -> provider router: Anthropic, OpenAI-compatible/Ollama, offline hashing embedder; extraction and conflict-check prompts), `mnemosyne-ingest` (secret scan, normalize, raw archive, extraction with verified source quotes, hash + embedding dedupe, conflict judge, one inbox commit per source), review `accept`/`edit`/`merge`/`reject` with `contested` marking, REST/MCP `ingest`, CLI `ingest`.
- M4 complete: `mnemosyne-notify` (pure reminder planner with lead days, due-date and overdue slots in each user's timezone; channel-agnostic `ReminderEvent`s recorded once in a Turso log, `migrations/0003_reminders.sql`; `DeliveryChannel` trait with `log` and `webhook`; per-user preferences seeded from config and overridable via API), the reminder scheduler in `mnemosyne-server`, commitment `complete`/`reopen` and `assignee`, REST/MCP/CLI for completion, preferences and the reminder feed, and new operations `update_commitment` and `manage_notifications` (user principals only).
- Done ahead of their milestones: `mnemosyne-web` (optional web UI, its own binary: static app with a strict CSP plus a pass-through limited to `/api/v1/*`; entry text is only ever added as DOM text) with an Administration section (`admin.js`); configuration in the database (`mnemosyne-config`, migrations `0004_admin_and_token_scope.sql` and `0005_configuration.sql`), the admin API in REST, MCP and CLI, live reconfiguration, a bootstrap admin token, all-spaces tokens; `GET /v1/session` and `mnemosyne-cli whoami`; the NixOS module `deploy/mnemosyne.nix` (hardened `mnemosyne` and `mnemosyne-web` services, no settings) and the VM test `deploy/vm-test.nix` (`checks.vm`). Since then: checked request types everywhere (MCP parses the REST types), adapter-based model providers, admin-defined roles (`migrations/0006_roles.sql`) and entry types (no built-ins: behaviour follows a type's `due_dates` and `extractable` options, never its name), multi-file ingest, and the name Mnemosyne.
- M5 in progress: `mnemosyne-telegram` v1 complete (separate REST client binary, hashed one-time Crockford base32 link codes in `migrations/0007_link_codes.sql`, outbound reminders over `webhook` push to `/reminders`, private-chat commands + `ingest` capture, `services.mnemosyne.telegram` NixOS service + VM test). Next in M5: make `mnemosyne-telegram` an interactive conversational agent (like Claude Code / Codex / Antigravity) that talks naturally and decides when to recall knowledge vs. create notes, plus the Telegram Desktop JSON history connector.

## Validation
```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
git diff --check
```
