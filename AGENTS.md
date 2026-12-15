# Memory agent guide

Entry point for agents working in this repository.

## Project at a glance
- An always-on memory and knowledge-sharing service (Rust). Knowledge lives as OKF Markdown files (YAML frontmatter) in git repositories, one per space, **outside this project**; their paths are service configuration.
- The service is the only writer of those repositories. The index (Turso) is a rebuildable cache.
- Design documents: [`docs/architecture.md`](docs/architecture.md) and [`docs/implementation-plan.md`](docs/implementation-plan.md).

## Constraints
- Rust edition 2024, resolver 3. Descriptive names; no one-letter identifiers except tiny loop indices.
- `memory-core` and `memory-okf` do no I/O beyond what their names say; keep framework code out of them.
- Reading OKF is permissive: unknown frontmatter keys must survive a round trip.
- Never write outside a space root: entry paths go through `EntryPath`.
- Model output is untrusted: source text is fenced with a nonce, extracted items need a verbatim quote, and the conflict judge may only name entries it was offered.
- Tests never call real model providers: use `ScriptedChatModel`, `HashingEmbedder`, or a loopback fake server.

## Status
- M0 complete: `memory-core` (lifecycle, spaces, claim attribution, entry kinds), `memory-okf` (permissive parse/render, property tests, wikilinks), `memory-store` (git-backed space, batch commits, archive, `hard_forget` history + ODB rewrite, external `RawArchive`), and hermetic `nix flake check` (`deploy/workspace-check.nix`).
- M1 complete: `memory-index` backed by embedded `turso` (`TursoIndex` behind `IndexStorage`), explicit SQL migrations (`migrations/0001_initial_index.sql`), space rebuilds with git revision watermarks, BM25 + dense vector hybrid search with lifecycle & `stale_after` freshness weighting, and wikilink/backlink graph queries.
- M2 complete: `memory-policy` (hashed/scoped/revocable tokens, space roles `owner`/`editor`/`reader`/`agent-only`, Turso audit log in `migrations/0002_policy_and_audit.sql`), `memory-server` (REST API + MCP Streamable HTTP over `/mcp`), `memory-cli` (REST client & CLI), and `deploy/package.nix`.
- M3 complete: `memory-llm` (task -> provider router: Anthropic, OpenAI-compatible/Ollama, offline hashing embedder; extraction and conflict-check prompts), `memory-ingest` (secret scan, normalize, raw archive, extraction with verified source quotes, hash + embedding dedupe, conflict judge, one inbox commit per source), review `accept`/`edit`/`merge`/`reject` with `contested` marking, REST/MCP `ingest`, CLI `ingest`.
- Next: M4 (commitment due dates, scheduler emitting reminder events, `memory-notify` delivery trait).

## Validation
```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
git diff --check
```
