# Mnemosyne: Architecture

## 1. Guiding principles
1. **Files are the source of truth, and the index is disposable.** OKF Markdown in git is canonical. Everything else (search, vectors, graph) is a rebuildable cache.
2. **The service is the only writer.** Clients never touch the repo directly, so validation, provenance and access control are always applied.
3. **Nothing enters the KB unreviewed at first.** Everything lands in an inbox with provenance, and promotion is a separate step.
4. **Provenance on every claim.** Each claim records its source, who said it, and whether it was stated or AI-inferred.
5. **Spaces are the security boundary.** Each space is its own repo, which makes isolation physical rather than a query filter.

## 2. Component overview

```mermaid
flowchart LR
  subgraph Clients
    MCP[AI clients via MCP]
    WEB[Web UI / PWA]
    CLI[CLI]
    TG[Telegram bot]
  end
  subgraph Service["Rust service (single binary)"]
    GW[API gateway: REST + MCP + auth tokens]
    POL[Policy / space ACL]
    CORE[Knowledge core: read, write, promote]
    PIPE[Ingestion pipeline]
    SCHED[Scheduler: pollers, reminders, staleness]
    IDX[Index: FTS + vectors + link graph]
  end
  subgraph Storage
    RAW[(Raw archive)]
    INBOX[(Inbox queue)]
    REPOS[(Git repos per space, OKF)]
    DB[(Turso: index, jobs, audit)]
  end
  subgraph Sources
    CHAT[Chat exports / agent pushes]
    GCAL[Google Calendar + Gmail]
    MSG[Telegram / Slack / others]
  end
  Clients --> GW --> POL --> CORE
  Sources --> PIPE --> INBOX --> CORE
  PIPE --> RAW
  CORE --> REPOS
  CORE --> IDX --> DB
  SCHED --> PIPE
  SCHED --> TG
```

| Component | Responsibility |
|---|---|
| Gateway | REST and MCP (HTTP) endpoints, token auth, per-token scopes |
| Policy | Resolves token to identity to allowed spaces and operations, plus audit logging |
| Knowledge core | CRUD on OKF documents, git commits, link maintenance, promotion and archive |
| Ingestion pipeline | normalize → extract (LLM) → dedupe → conflict-check → inbox |
| Index | Full-text, embeddings, backlink graph, rebuilt from the repos at any time |
| Scheduler | Pollers, commitment reminders, `stale_after` sweeps, digests |
| LLM router | Config maps four routes (chat and embeddings, each for ordinary and private spaces) to local or cloud models; private text reaches only the private routes |

## 3. Storage & hybrid model
- **Canonical storage:** OKF in git (one repo per space, outside this project), with a Turso (embedded, SQLite-compatible) index alongside.
- **Commit rate:** batch writes and commit per logical operation rather than per fact.
- **Hard-forget:** raw material lives outside git in `RawArchive`. Forgetting an entry performs an explicit, audited history and ODB rewrite of that space's repository plus index/raw purge.
- **Hybrid model:** typed facts carry `type` and frontmatter fields (Knowledge Base side); free-form concept notes link via `[[wikilinks]]` (Second Brain side) in the same OKF format.

## 4. Knowledge model
- **Typed entries:** commitment, decision, person, preference, project, event, reference, concept, sensitive (plus arbitrary custom OKF types).
- **Lifecycle states:** `inbox → active → contested → stale → archived`.
- **Claim attribution:** `stated-by-owner`, `stated-by-other`, `ai-inferred`. Inferred claims are visibly marked.
- **Progressive disclosure:** `index.md` per space and per folder, which agents read first before drilling down.

## 5. Multi-user and privacy model
- **Space:** a git repo with members and roles (`owner`, `editor`, `reader`, `agent-only`).
- **Tokens:** belong to a user or an agent, stored hashed, revocable, scoped to spaces and operations.
- **Promotion:** private-to-shared is an explicit action copying a redacted version and recording an approver.
- **Audit log:** every read and write is recorded with token, space and operation in Turso (never in git).

## 6. Deployment (NixOS)
- Ships as a Nix package and NixOS module from this repository (same pattern as `anning` and `lamy`), imported into `hosts/ephen/apps.nix` in the `infrastructure` repo behind Caddy (`memory.ephen.net` placeholder) on a loopback port.
- Knowledge repos, raw archive, and Turso database paths are service configuration outside this project.

## 7. Telegram (M5 design)
- **Separate binary `mnemosyne-telegram`**, a client of the REST gateway like `mnemosyne-web` and the CLI. It is an optional systemd unit; it never touches state files or space repositories, so untrusted Telegram input stays away from `master.key`, `policy.turso` and the repos.
- **Bot token** is held only by the bot process. It is not stored in the service configuration.
- **Reminders (outbound):** a new `DeliveryChannel` kind (loopback push) POSTs the `ReminderEvent` to a local endpoint on the bot, authenticated with a shared bearer secret (sealed in configuration, as webhook tokens are). The bot formats the message, adds inline buttons (complete, open), and calls `sendMessage`. The scheduler's membership re-check, retry and abandon rules apply unchanged. The bot is down means the delivery fails and retries on later ticks.
- **Linking:** a user creates a one-time, short-lived link code (web UI, CLI or REST; audited, user principals only) and sends `/link <code>` to the bot. The service redeems it and stores the verified `principal_id` <-> Telegram `chat_id` pair. Unlinked chats get no access; unlinking is available from both sides.
- **Inbound (capture and review):** the bot acts as the linked user with a scoped per-user token minted at link time (revocable, never wider than the user's own). Free text and forwarded messages go to `ingest`; `/inbox` lists proposals with accept/reject buttons through the existing review calls. Every action is audited like any other token.
- **Planned — conversational agent mode:** today the bot is a thin command/ingest surface over the REST API. Next, it should run an interactive tool-calling chat loop (like Claude Code, Codex, or Antigravity) so the user can talk to it naturally and the model decides when to search/read for recall, when to propose knowledge notes or commitments (`remember` / `ingest`), and when to just answer—still acting strictly through the user's scoped token.
- **Polling:** only the bot calls `getUpdates` (or receives the webhook).
