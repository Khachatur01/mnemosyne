# Memory agent guide

Entry point for agents working in this repository.

## Project at a glance
- An always-on memory and knowledge-sharing service (Rust). Knowledge lives as OKF Markdown files (YAML frontmatter) in git repositories, one per space, **outside this project**; by default under the state directory (`<state-dir>/spaces/<id>`).
- The service is the only writer of those repositories. The index (Turso) is a rebuildable cache.
- The server takes only `--state-dir` and `--listen`. State that is not a cache lives in Turso files there, apart from the index: configuration revisions and sealed secrets (`config.turso` + `master.key`), access and audit (`policy.turso`), reminders (`notify.turso`).
- Design documents: [`docs/architecture.md`](docs/architecture.md) and [`docs/implementation-plan.md`](docs/implementation-plan.md).

## Constraints
- Rust edition 2024, resolver 3. Descriptive names; no one-letter identifiers except tiny loop indices.
- `memory-core` and `memory-okf` do no I/O beyond what their names say; keep framework code out of them.
- Reading OKF is permissive: unknown frontmatter keys must survive a round trip.
- Never write outside a space root: entry paths go through `EntryPath`.
- Model output is untrusted: source text is fenced with a nonce, extracted items need a verbatim quote, and the conflict judge may only name entries it was offered.
- Tests never call real model providers: use `ScriptedChatModel`, `HashingEmbedder`, or a loopback fake server.
- Reminders reach only users who can still read the space: the scheduler re-checks membership each tick, and the reminder feed re-checks token scope.
- Configuration has no file and no Nix options: it changes only through the admin API (`AdminAction`, REST `/v1/admin/actions`, MCP `administer`, `memory-cli admin`), each change through `MemoryService::reconfigure`, which validates and builds the new runtime before committing a revision. Only user principals marked admin, with `administer` in scope, pass. Secrets never leave the server once stored. `ServerConfig` (TOML) remains only as a seed for tests and embedding.

## Status
- M0 complete: `memory-core` (lifecycle, spaces, claim attribution, entry kinds), `memory-okf` (permissive parse/render, property tests, wikilinks), `memory-store` (git-backed space, batch commits, archive, `hard_forget` history + ODB rewrite, external `RawArchive`), and hermetic `nix flake check` (`deploy/workspace-check.nix`).
- M1 complete: `memory-index` backed by embedded `turso` (`TursoIndex` behind `IndexStorage`), explicit SQL migrations (`migrations/0001_initial_index.sql`), space rebuilds with git revision watermarks, BM25 + dense vector hybrid search with lifecycle & `stale_after` freshness weighting, and wikilink/backlink graph queries.
- M2 complete: `memory-policy` (hashed/scoped/revocable tokens, space roles `owner`/`editor`/`reader`/`agent-only`, Turso audit log in `migrations/0002_policy_and_audit.sql`), `memory-server` (REST API + MCP Streamable HTTP over `/mcp`), `memory-cli` (REST client & CLI), and `deploy/package.nix`.
- M3 complete: `memory-llm` (task -> provider router: Anthropic, OpenAI-compatible/Ollama, offline hashing embedder; extraction and conflict-check prompts), `memory-ingest` (secret scan, normalize, raw archive, extraction with verified source quotes, hash + embedding dedupe, conflict judge, one inbox commit per source), review `accept`/`edit`/`merge`/`reject` with `contested` marking, REST/MCP `ingest`, CLI `ingest`.
- M4 complete: `memory-notify` (pure reminder planner with lead days, due-date and overdue slots in each user's timezone; channel-agnostic `ReminderEvent`s recorded once in a Turso log, `migrations/0003_reminders.sql`; `DeliveryChannel` trait with `log` and `webhook`; per-user preferences seeded from config and overridable via API), the reminder scheduler in `memory-server`, commitment `complete`/`reopen` and `assignee`, REST/MCP/CLI for completion, preferences and the reminder feed, and new operations `update_commitment` and `manage_notifications` (user principals only).
- Done ahead of their milestones: `memory-web` (optional web UI, its own binary: static app with a strict CSP plus a pass-through limited to `/api/v1/*`; entry text is only ever added as DOM text) with an Administration section (`admin.js`); configuration in the database (`memory-config`, migrations `0004_admin_and_token_scope.sql` and `0005_configuration.sql`), the admin API in REST, MCP and CLI, live reconfiguration, a bootstrap admin token, all-spaces tokens; `GET /v1/session` and `memory-cli whoami`; the NixOS module `deploy/memory.nix` (hardened `memory` and `memory-web` services, no settings) and the VM test `deploy/vm-test.nix` (`checks.vm`).
- Next: M5 (Telegram bot adapter and history connector; a Telegram `DeliveryChannel`).

## Validation
```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
git diff --check
```
