# Mnemosyne: Architecture

## 1. Guiding principles
1. **Files are the source of truth, and the index is disposable.** OKF Markdown in git is canonical. Everything else (search, vectors, graph) is a rebuildable cache.
2. **The service is the only writer.** Clients never touch the repo directly, so validation and provenance are always applied.
3. **Nothing enters the KB unreviewed at first.** Everything lands in an inbox with provenance, and promotion is a separate step.
4. **Provenance on every claim.** Each claim records its source, who said it, and whether it was stated or AI-inferred.
5. **One owner, one vault.** The service serves one person. All knowledge is one git repository (the vault), and one owner token opens everything; there is no access control inside.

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
    GW[API gateway: REST + MCP + owner token]
    CORE[Knowledge core: read, write, promote]
    PIPE[Ingestion pipeline]
    SCHED[Scheduler: pollers, reminders, staleness]
    IDX[Index: FTS + vectors + link graph]
  end
  subgraph Storage
    RAW[(Raw archive)]
    INBOX[(Inbox queue)]
    REPOS[(Vault: one git repo, OKF)]
    DB[(Turso: index, jobs, reminders, config)]
  end
  subgraph Sources
    CHAT[Chat exports / agent pushes]
    GCAL[Google Calendar + Gmail]
    MSG[Telegram / Slack / others]
  end
  Clients --> GW --> CORE
  Sources --> PIPE --> INBOX --> CORE
  PIPE --> RAW
  CORE --> REPOS
  CORE --> IDX --> DB
  SCHED --> PIPE
  SCHED --> TG
```

| Component | Responsibility |
|---|---|
| Gateway | REST and MCP (HTTP) endpoints; accepts the owner token (`admin.token`) and nothing else |
| Knowledge core | CRUD on OKF documents, git commits, link maintenance, promotion and archive |
| Ingestion pipeline | normalize → extract (LLM) → dedupe → conflict-check → inbox |
| Index | Full-text, embeddings, backlink graph, rebuilt from the repos at any time |
| Scheduler | Pollers, reminders (once, repeating, and deadlines with lead-day, due-day and overdue notices; entries carry no dates), `stale_after` sweeps, digests |
| LLM router | Config maps four routes (`chat`, `agent`, `embed` and `transcribe`) to local or cloud models; chat models also hold conversations with tool calls |
| Assistant | `POST /v1/converse`: a stateless tool loop on the `agent` model over a read-and-propose subset of the MCP tools (no direct edits or administration); clients send the conversation |
| Files and speech | `POST /v1/ingest/file` takes any file and decides: text, Markdown and chat JSON as they are, PDF and DOCX for their text (`mnemosyne_ingest::files`), audio through the `transcribe` route (an OpenAI-compatible `/audio/transcriptions` adapter), anything else refused; the text then goes through ingest as usual |

## 3. Storage & hybrid model
- **Canonical storage:** OKF in git (one repository, the vault at `<state-dir>/vault`, outside this project), with a Turso (embedded, SQLite-compatible) index alongside.
- **Vault layout:** `index.md` at the root; entries under `entries/<type folder>/`; proposals in `inbox/`; archived entries in `archive/entries/` and rejected proposals in `archive/inbox/`. Type folders live only under `entries/`, so they never meet the service's own folders.
- **Commit rate:** batch writes and commit per logical operation rather than per fact.
- **Hard-forget:** raw material lives outside git in `RawArchive`. Forgetting an entry performs an explicit history and ODB rewrite of the vault plus index/raw purge.
- **Hybrid model:** typed facts carry `type` and frontmatter fields (Knowledge Base side); free-form concept notes link via `[[wikilinks]]` (Second Brain side) in the same OKF format.

## 4. Knowledge model
- **Typed entries:** commitment, decision, person, preference, project, event, reference, concept, sensitive (plus arbitrary custom OKF types).
- **Lifecycle states:** `inbox → active → contested → stale → archived`.
- **Claim attribution:** `stated-by-owner`, `stated-by-other`, `ai-inferred`. Inferred claims are visibly marked.
- **Progressive disclosure:** `index.md` per folder, which agents read first before drilling down.
- **Links:** `[[entries/people/sam]]` names an entry by its path without `.md`. A link by a unique file name (`[[sam]]`) is written out as the full path when the entry is saved.

## 5. Owner and access
- **One owner.** The service has one user. On first start it writes a random owner token to `<state-dir>/admin.token` (mode 0640). Every client (web UI, CLI, MCP agents, the Telegram bot) presents that token and may do everything; anything else gets 401. `reset-admin-token` writes a new one.
- **Owner names** in the configuration tell extraction which speakers are the owner, so their statements are `stated-by-owner`.
- **No inner access control.** There are no users, agents, roles, scopes or audit log. Whoever should not see everything should not hold the token.

## 6. Deployment (NixOS)
- Ships as a Nix package and NixOS module from this repository (same pattern as `anning` and `lamy`), imported into `hosts/ephen/apps.nix` in the `infrastructure` repo behind Caddy (`memory.ephen.net` placeholder) on a loopback port.
- The vault, raw archive, and Turso databases live in the state directory (`/var/lib/mnemosyne`), outside this project.

## 7. Telegram (M5 design)
- **Separate service `mnemosyne-telegram`**, a client of the REST gateway like `mnemosyne-web` and the CLI, with its own page and API (`/api/v1/*`, the owner token checked against the server) for its Telegram token, pairing chats, conversation settings and optionally a model of its own (it then runs the shared assistant loop itself, calling the server's MCP tools), and its own state directory (secrets sealed under its own key). It is an optional systemd unit; it never touches the server's state files or the vault, so untrusted Telegram input stays away from the server's `master.key` and the repository.
- **Bot token** is held only by the bot process. It is not stored in the service configuration.
- **Reminders (outbound):** an ordinary `webhook` channel POSTs the `ReminderEvent` to a local endpoint on the bot, authenticated with a shared bearer secret (sealed in configuration, as webhook tokens are). The bot formats the message, adds inline buttons, and sends it to every linked chat. The scheduler's retry and abandon rules apply unchanged. The bot is down means the delivery fails and retries on later ticks.
- **Pairing:** the bot pairs chats itself, with its own page and API; the service knows nothing about chats.
- **Inbound (capture and review):** the bot acts with the owner token. Free text and forwarded messages go to `ingest`; `/inbox` lists proposals with accept/reject buttons through the existing review calls.
- **Planned — conversational agent mode:** today the bot is a thin command/ingest surface over the REST API. Next, it should run an interactive tool-calling chat loop (like Claude Code, Codex, or Antigravity) so the owner can talk to it naturally and the model decides when to search/read for recall, when to propose knowledge notes (`remember` / `ingest`) or set reminders and deadlines, and when to just answer.
- **Polling:** only the bot calls `getUpdates` (or receives the webhook).
