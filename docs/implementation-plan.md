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
| `memory-policy` | Tokens (hashed, scoped, revocable), users, spaces, roles, audit log |
| `memory-notify` | Reminder events, delivery-channel trait, per-user preference |
| `memory-server` | Binary: REST, MCP (HTTP), scheduler, config loading |
| `memory-cli` | CLI client over REST |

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
- **M4 — Commitments and reminders:** commitment due dates, scheduler emitting channel-agnostic reminder events, pluggable delivery trait + per-user preference.
- **M5 — Telegram:** bot adapter (inbound capture & inbox review, explicit user link step) + history connector.
- **M6 — Deploy to the ephen VPS:** NixOS module (`deploy/memory.nix`), VM test (`deploy/vm-test.nix`), `infrastructure` wiring behind Caddy, encrypted backups, rate limiting.
- **M7 — Chat history imports and web UI:** Claude/ChatGPT/Gemini/coding-agent importers; web UI & PWA.
- **M8 — Lifecycle and multi-user hardening:** `stale_after` sweeps, conflict resolution flow, private-to-shared promotion, auto-accept rules, Google Calendar & Gmail pollers.
