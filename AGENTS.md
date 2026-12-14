# Memory agent guide

Entry point for agents working in this repository.

## Project at a glance
- An always-on memory and knowledge-sharing service (Rust). Knowledge lives as OKF Markdown files (YAML frontmatter) in git repositories, one per space, **outside this project**; their paths are service configuration.
- The service is the only writer of those repositories. The index (Turso) is a rebuildable cache.
- Design documents: architecture proposal and implementation plan (milestones M0–M8) in the planning conversation artifacts.

## Constraints
- Rust edition 2024, resolver 3. Descriptive names; no one-letter identifiers except tiny loop indices.
- `memory-core` and `memory-okf` do no I/O beyond what their names say; keep framework code out of them.
- Reading OKF is permissive: unknown frontmatter keys must survive a round trip.
- Never write outside a space root: entry paths go through `EntryPath`.

## Status
- M0 in progress: `memory-core` (lifecycle), `memory-okf` (parse/render/links), `memory-store` (git-backed space, atomic writes, archive) done.
- Not yet: hard-forget history-rewrite prototype, CI, Nix package/module.

## Validation
```bash
nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace'
git diff --check
```
