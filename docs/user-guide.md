# Mnemosyne: User Guide

This guide explains how to set up and use the memory service: storing and finding knowledge, reviewing what agents and imports propose, reminders and deadlines, connecting AI agents over MCP, and configuring the server. For the design behind it, see [`architecture.md`](architecture.md); for build and development, see the [README](../README.md).

Examples assume the server at `http://127.0.0.1:7810` and the web UI at `http://127.0.0.1:7811` (the ports on the `rogstrix` host). A standalone server defaults to `8080` and `8081`.

**Contents**

1. [Ideas you need](#1-ideas-you-need)
2. [First start](#2-first-start)
3. [The web UI](#3-the-web-ui)
4. [The command line](#4-the-command-line)
5. [Writing knowledge](#5-writing-knowledge)
6. [Reviewing the inbox](#6-reviewing-the-inbox)
7. [Ingesting sources](#7-ingesting-sources)
8. [Searching and reading](#8-searching-and-reading)
9. [Reminders](#9-reminders)
10. [Connecting AI agents (MCP)](#10-connecting-ai-agents-mcp)
11. [Configuration](#11-configuration)
12. [Running the service](#12-running-the-service)
13. [Troubleshooting](#13-troubleshooting)
14. [Reference](#14-reference)

---

## 1. Ideas you need

**One owner.** The service belongs to one person, its owner. There are no other users, roles or permissions: every client (the web UI, the CLI, AI agents, the Telegram bot) uses the same **owner token**, a secret string the server writes to `admin.token` in its state directory. Whoever holds the token may do everything; a request without it is refused. Give it only to programs you trust with all of your notes.

**The vault.** All knowledge is one git repository of Markdown files, the vault, at `vault/` in the state directory.

**Entries.** Each piece of knowledge is one Markdown file with a YAML header (the OKF format), for example:

```markdown
---
type: decision
title: 'Winter holiday: Tsaghkadzor'
status: active
sources:
- api:owner
attribution: stated-by-owner
reviewed_by: owner
---
Decided on 2026-11-30 to go skiing. Ask [[entries/people/sam]] about the cabin.
```

Every entry has a **type** from the list you keep. A new server starts with `commitment`, `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept`, `sensitive` and `routine`; you may change or remove any of them and add others (see [Entry types](#entry-types)). Types carry no behaviour of their own: dates and schedules are [reminders](#9-reminders), linked to entries. The type chooses the folder an entry goes to, under `entries/` (`entries/commitments/`, `entries/decisions/`, `entries/people/`, …).

**Vault layout.** Entries live apart from the service's own files, so a type's folder can never meet them:

| Path | Holds |
|------|-------|
| `index.md` | The vault's own page (type `index`) |
| `entries/<folder>/…` | Every entry, in its type's folder |
| `inbox/` | Proposals waiting for review |
| `archive/entries/…` | Archived entries, under their path |
| `archive/inbox/…` | Rejected proposals |

Paths and links always name the whole vault path: `entries/people/sam.md`, `[[entries/people/sam]]`.

**Links.** `[[wikilinks]]` link entries to each other by path, without `.md`: `[[entries/people/sam]]`. You may also write just the file name, `[[sam]]`: when exactly one entry has that name, the server writes the link out in full (`[[entries/people/sam]]`) when it saves the entry (when you propose it, and again when it is accepted, edited or merged). `[[path|label]]` shows a label instead of the path.

**Review first.** Nothing becomes trusted knowledge on its own. New entries, whether typed by you, proposed by an AI agent or extracted from an imported chat, land in the **inbox**. You then accept, edit, merge or reject them.

**Lifecycle.** An entry's `status` is one of:

| Status | Meaning |
|---|---|
| `inbox` | Proposed, waiting for review. Hidden from search unless asked for |
| `active` | Reviewed and trusted |
| `contested` | Contradicted by another accepted entry; both are kept and point at each other |
| `stale` | Past its `stale_after` date; ranked lower until checked again |
| `archived` | Rejected or retired; kept for history, hidden unless asked for |

**Provenance.** Every entry records where it came from (`sources`) and its **attribution**: `stated-by-owner` (you said it), `stated-by-other` (someone else said it) or `ai-inferred` (a model concluded it). Entries extracted from a source also carry the verbatim `quotes` that support them.

**Everything is in git.** The service is the only writer of the vault, and every change is a commit. You can read the vault with any git or Markdown tool, and the history shows what changed when.

---

## 2. First start

### On the NixOS host

The service runs as two systemd units: `mnemosyne` (the server) and `mnemosyne-web` (the web UI). After `sudo nixos-rebuild switch`:

```bash
systemctl status mnemosyne mnemosyne-web
journalctl -u mnemosyne -f              # server log, including reminders sent to the journal
```

On its first start the server creates the vault and writes the owner token to `/var/lib/mnemosyne/admin.token`. The file is readable by the `mnemosyne` group. Your account is in that group, but group membership only applies after you log in again; until then use `sudo`:

```bash
cat /var/lib/mnemosyne/admin.token          # after logging in again
sudo cat /var/lib/mnemosyne/admin.token     # before that
```

### Standalone

```bash
mnemosyne-server --state-dir ~/mnemosyne-state --listen 127.0.0.1:8080
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

The server prints where it wrote the owner token.

### Setup checklist

Open the web UI, paste the owner token, and go to **Admin**:

1. **Models → Add a provider.** For search that understands meaning, add an `openai-compatible` provider (a local Ollama at `http://127.0.0.1:11434/v1`, or a hosted API) and route **embed** to one of its embedding models, such as `nomic-embed-text`. To extract entries from pasted text you also need a chat model for **chat** (see [Models](#models)). Without any model, search still matches words and exact duplicates are still caught.
2. **General → Owner names.** The names you go by in chats and notes, so extraction knows which statements are yours.
3. **Reminders → Add a channel.** Add `journal` of kind `log` to see reminders in the server log, or a webhook (see [Reminders](#reminders-1)). Then turn reminders on under **Settings**.
4. Optionally connect AI agents ([MCP](#10-connecting-ai-agents-mcp)) and the [Telegram bot](#telegram-bot).

Each step takes effect at once; no restart is needed.

---

## 3. The web UI

Sign in with the owner token. Tick **Keep me signed in on this device** to remember it in this browser; otherwise it lasts until the tab closes.

| Page | What you do there |
|---|---|
| **Search** | Find entries by words and meaning. Filter by type; include inbox or archived entries |
| *Entry* (from any link) | Read an entry: rendered Markdown, metadata, sources, links to and from it, and its reminders (**Done**, **Cancel**, **Add a reminder**) |
| **Graph** | Entries as dots and their [[wikilinks]] as lines, like Obsidian: colours by type (click a type to hide it), bigger dots for more links, dashed dots for links to entries not written yet. Drag, scroll to zoom, hover to light up an entry's neighbours, click to open it. **Show in the graph** on an entry draws its neighbourhood 1 to 3 links deep |
| **Assistant** | Talk with a model that searches your vault and writes things down for you (see below) |
| **Inbox** | Review proposals: accept, edit, merge, reject. Shows source quotes, the model's confidence, and contradictions |
| **Remember** | Write an entry. It goes to the inbox |
| **Ingest** | Paste text or pick a file; a model proposes entries from it |
| **Reminders** | Everything time-bound: set reminders and deadlines, see what is coming (overdue deadlines first), and what was sent and how |
| **Settings** | Your reminder settings |
| **Admin** | Entry types, models, reminder channels, general settings, and the configuration history |

Forms offer choices instead of free text wherever the set is known (entry types, time zones, reminder days), and actions that would be refused are disabled with the reason beside them. The server checks everything again.

**Changing an entry.** Below an entry, **Edit** changes its title, type, text, status, stale-after date, attribution, author and sources; only what you changed is saved, and an emptied field is removed. Status offers only the allowed next steps: archiving moves the entry under `archive/` (`entries/decisions/plan.md` becomes `archive/entries/decisions/plan.md`), making an archived entry active moves it back. **Move or rename** gives it a new path inside `entries/`; links to it in other entries are rewritten and its reminders follow it. **Delete** removes it after you confirm (git history keeps it) and lists the entries whose links now lead nowhere. Inbox proposals are changed through review instead, and the vault's `index.md` offers none of these.

**The Assistant.** Ask questions and tell it things in plain language; it searches and reads your vault to answer, and what you ask it to keep goes to the inbox for review (see [The assistant](#the-assistant)). Enter sends, Shift+Enter starts a new line. A reply can take a while, since the model may look several things up first; under each reply a muted line lists the tools it used, marking any that failed. The conversation lives only in the open page: it is gone after a reload or sign-out, and **New conversation** starts over. If the reply fails, the error shows under the box and your message stays there to send again. It needs a model on the `agent` route, or on `chat` when `agent` is empty.

---

## 4. The command line

`mnemosyne-cli` does everything the web UI does. Point it at the server and the owner token:

```bash
export MNEMOSYNE_URL=http://127.0.0.1:7810          # set for you on the NixOS host
export MNEMOSYNE_TOKEN_FILE=/var/lib/mnemosyne/admin.token  # or MNEMOSYNE_TOKEN=...
mnemosyne-cli whoami
```

Prefer `MNEMOSYNE_TOKEN_FILE` or `MNEMOSYNE_TOKEN` to `--token`, which would show the secret in the process list. Add `--json` to any command for the raw API response. `mnemosyne-cli <command> --help` lists every option.

```bash
mnemosyne-cli search "passport"
mnemosyne-cli read entries/commitments/renew-passport.md
mnemosyne-cli remember --type commitment --title "Renew passport" \
  --body "Before the March trip." --due 2027-02-01
mnemosyne-cli ingest notes.md --format markdown
mnemosyne-cli inbox list
mnemosyne-cli inbox accept inbox/renew-passport.md
mnemosyne-cli upcoming
mnemosyne-cli finish 1f3a9c2e7b6d4a10                 # the passport is renewed
mnemosyne-cli notify set --lead-days 7,1 --at 09:00 --timezone Asia/Yerevan --channel journal
mnemosyne-cli reminders
mnemosyne-cli admin show
```

The full list is in [CLI commands](#cli-commands).

---

## 5. Writing knowledge

Write an entry from **Remember** in the web UI, with `mnemosyne-cli remember`, through REST `POST /v1/inbox`, or from an AI agent with the MCP `remember` tool. Every new entry goes to the inbox first. Exact repeats and near-identical entries are refused at once as duplicates. The entry is saved without waiting for the chat model; the model then compares it with related entries in the background, and the inbox shows if it contradicts or adds to one (until then it says it is still being compared). A check cut short by a restart runs when the server starts again.

| Field | Meaning |
|---|---|
| Type | One of the types the server offers (Admin → Entry types) |
| Title | Short name; also used to build the file name |
| Text (body) | Markdown. Link other entries with `[[path/to/entry]]` (`.md` optional), `[[name]]` or `[[path\|label]]` |
| Due | Optional deadline, `YYYY-MM-DD`, for any type. Accepting the proposal sets a deadline reminder linked to the entry (see [Deadlines](#deadlines)); the entry itself keeps no date |
| Stale after | A date after which the entry should be checked again; it then ranks lower in search |
| Attribution | `stated-by-owner`, `stated-by-other` or `ai-inferred`. Defaults to `stated-by-owner`, and to `ai-inferred` for the MCP `remember` tool |
| Sources | Where it came from: URLs, "meeting 2026-12-01", a message id |
| Path | Where the accepted entry should live, such as `entries/people/sam.md`. Default: the type's folder under `entries/` and the title, for example `entries/commitments/renew-passport.md`. A path you give must be inside `entries/` |

Other header fields of your own can be added with `--extra KEY=VALUE` or `extra`.

**Duplicates.** The service checks a new entry against the vault. An exact duplicate (same type, title and text) or, with an embedder configured, a near duplicate is not saved: the answer is `duplicate`, naming the entry that already says it. If an existing entry is related, the proposal is marked as **refining** it (consider merging) or **contradicting** it.

**Secrets are refused.** Text containing what looks like an API key (Anthropic, OpenAI, GitHub, GitLab, Slack, AWS, Google) or a private key is rejected, because once committed a secret stays in git history.

---

## 6. Reviewing the inbox

In the web UI, open **Inbox**. Each proposal shows its type, attribution, the model's confidence, who said it (for extracted items), the verbatim source quotes, where it will go when accepted, and warnings:

- **Contradicts …**: it conflicts with existing entries. If you accept it, both it and those entries become `contested` and link to each other through `contested_by`, so neither is silently overwritten.
- **Adds to …**: it refines or repeats an existing entry. Merging is usually better than accepting a second entry.
- **Still being compared**: the chat model has yet to compare an entry you or an agent wrote with related ones; refresh in a moment.

The decisions:

| Decision | Result |
|---|---|
| **Accept** | The entry moves to its destination path with status `active` and `reviewed_by` set |
| **Edit…** | Change title, type, destination, stale date or text. **Save, keep in inbox** keeps it for later; **Accept with changes** saves and accepts in one step |
| **Merge…** | Folds the proposal into an existing entry: its text is appended (or replaced by the text you give), sources and quotes are combined, and the proposal is removed, so the vault keeps no second copy for tools like Obsidian to show (git history still has it). **Draft merged text** asks the **chat** model to combine both texts into one, saying each fact once; nothing changes until you check the draft and press **Merge** |
| **Reject** | Moves the proposal to `archive/inbox/` with status `archived`. A rejected item is remembered, so the same text is not proposed again |

CLI equivalents:

```bash
mnemosyne-cli inbox list
mnemosyne-cli inbox accept inbox/sam-moved.md --destination entries/people/sam.md --title "Sam"
mnemosyne-cli inbox edit inbox/sam-moved.md --body "Moved to Gyumri in 2026."
mnemosyne-cli inbox merge inbox/sam-moved.md --into entries/people/sam.md
# Let the chat model draft the merged text, check it, then merge with it:
mnemosyne-cli inbox draft-merge inbox/sam-moved.md --into entries/people/sam.md > merged.md
mnemosyne-cli inbox merge inbox/sam-moved.md --into entries/people/sam.md --body "$(cat merged.md)"
mnemosyne-cli inbox reject inbox/noise.md
```

An AI agent holding the token can review too (MCP `review_inbox`). If you want to see everything an agent writes, tell it in its instructions to propose only, and review yourself.

---

## 7. Ingesting sources

Ingesting turns raw material (notes, an email, a document, a chat export) into proposed entries. It needs a model routed to **chat** (see [Models](#models)); without one the server answers "not configured".

Ingest runs in the background. Submitting checks the source at once (size, format, secrets, number of parts, a model routed) and queues it; a worker reads queued sources one at a time, oldest first, and the request returns straight away with a **job**. A job is `queued`, `running` (with progress in parts), then `done` (with its report), `failed` (with the reason) or `cancelled`. A queued job can be cancelled; a running one stops after the part it is on and keeps what the parts read so far proposed (to read the rest, ingest the source again with **Extract again**; what was found already is recognised as a duplicate). Jobs survive a restart: one that was running starts again. Finished jobs are kept for 90 days.

In the web UI, open **Ingest**, choose one or more files (each is sent as it is and becomes its own job; see **Any file** below) or paste text, and press **Extract**. **Ingest jobs** below follows them while the page is open; you can leave and come back. From the CLI:

```bash
mnemosyne-cli ingest meeting-notes.txt
mnemosyne-cli ingest --format markdown journal.md
mnemosyne-cli ingest --format chat-json export.json --owner Khachatur --owner Kh
mnemosyne-cli ingest letter.txt --captured-at 2026-11-02T10:00:00Z
cat email.txt | mnemosyne-cli ingest --source-kind email --source-reference "inbox/2026-12-14"
mnemosyne-cli ingest-jobs                     # newest first
mnemosyne-cli ingest-job 3f988cc7a87a601e     # one job, with its report when done
mnemosyne-cli cancel-ingest 3f988cc7a87a601e
```

**Any file.** `mnemosyne-cli ingest-file`, the web UI's file picker, the Telegram bot and `POST /v1/ingest/file` (MCP `ingest_file`) send a file as it is, and the server decides what to do with it:

| File | Read as |
|---|---|
| `.txt`, `.log`, `.csv`, `.html`, other UTF-8 text | text |
| `.md`, `.markdown` | Markdown |
| `.json` shaped like a chat transcript (below) | chat JSON; other JSON as text |
| `.pdf` | the text of its pages (scans without a text layer are refused) |
| `.docx` | the text of its paragraphs |
| audio: `.ogg`/`.oga`/`.opus` (Telegram voice notes), `.mp3`, `.m4a`, `.wav`, `.webm`, `.flac`, `.aac`, `.mp4` | transcribed with the **transcribe** model route, then read as text |
| anything else (images, archives, …) | refused, with the reason |

Files are at most 25 MiB. The answer says what the file was read as and, for audio, gives the transcript; the job then runs as any other. `mnemosyne-cli transcribe` (`POST /v1/transcribe`, MCP `transcribe`) only transcribes and stores nothing.

```bash
mnemosyne-cli ingest-file minutes.pdf
mnemosyne-cli ingest-file voice-note.ogg --source-kind phone
mnemosyne-cli transcribe interview.m4a
```

**When it was written.** Give the time the material was written (web UI **Written at**, `--captured-at`, `captured_at`) when it is not today, so that words like "tomorrow" in it become the right dates.

**Formats.** `text` (default), `markdown`, or `chat-json`: a transcript as `{"messages": [{"speaker": "Anna", "text": "…", "sent_at": "2026-12-01T10:00:00Z"}]}` or a bare array of such messages.

**What happens:**

1. The text is scanned for secrets (refused if found) and normalized.
2. The original is stored once in the raw archive (`raw/`), addressed by its content. Sending the same material again extracts nothing new unless you tick **Extract again** (`--force`).
3. The text is split into parts and each part is sent to the chat model. Each proposed item must quote the source word for word; items whose quote is not found in the text are dropped, so a model cannot invent facts with a fake citation. The comparison ignores case, spacing, quote and dash styles and Markdown marks such as `**bold**` and headings, and the report shows the quote that was not found. When a model repeats an item within a part, it is kept once and the report says so.
4. Attribution is corrected from the quoted speaker: if the speaker is one of your owner names (Admin → General, or the names you pass with `--owner`), it is `stated-by-owner`, otherwise `stated-by-other`.
5. Duplicates of existing entries are dropped. With a chat model routed, related entries are offered to a judge, which marks each proposal as a duplicate, a refinement or a contradiction.
6. Each part's new proposals land in the inbox in one commit as soon as the part is read, so they appear while the job runs, and later parts are checked against them for duplicates. The Inbox page says when sources are still being read.

The report lists the proposals added, the items already known, the items dropped and why, and any warnings.

---

## 8. Searching and reading

Search looks through the titles and text of the entries in the vault. It combines word matching (BM25) with meaning (vectors from the **embed** model, if configured; without one, search matches words only). Results rank lower when an entry is `contested`, `stale` or past its `stale_after` date. Inbox and archived entries are left out unless you ask for them.

```bash
mnemosyne-cli search "who is the photographer"
mnemosyne-cli search tax --type commitment --include-inbox --limit 10
mnemosyne-cli search tax --as-of 2027-06-01       # rank staleness as of a date
```

Reading an entry shows its full text and header, the entries it links to, and the entries that link to it:

```bash
mnemosyne-cli read entries/people/sam.md
mnemosyne-cli read index.md
```

---

## 9. Reminders

Entries hold knowledge; time lives in reminders. A reminder is a message, optionally about an entry, that fires once (after a wait or at a time), again and again (a cron schedule), or as a **deadline**. Every reminder goes through the same log and the same channels, and can be snoozed or marked done.

### Deadlines

A deadline is a date by which something must be done, such as "Renew passport" by 2027-02-01. Until you mark it done it sends notices at your delivery time: on the days before it that you chose, on the day itself, and then every few days while it is overdue (see [Your reminder settings](#your-reminder-settings)).

A deadline comes from:

- **Reminders → Set a reminder → By a date (deadline)** in the web UI, `mnemosyne-cli remind MESSAGE --due 2027-02-01`, or `due` in `POST /v1/reminders` and the MCP `set_reminder` tool. The date is today or later, at most a year away, read in your time zone.
- **A proposal with a date.** Extraction notices when something must be done by a date, and **Remember** has an optional **Deadline**; the inbox shows it. Accepting the proposal (or merging it into an entry) sets the deadline, linked to the entry. The entry itself keeps no date.

Mark it done with **Done** on the Reminders page, on the entry's page, in Telegram, or on any of its sent notices; or `mnemosyne-cli finish ID` (`POST /v1/reminders/upcoming/{id}/done`, MCP `finish_reminder`). It then sends no more. **Cancel** removes it without marking it done.

```bash
mnemosyne-cli remind "Renew passport" --due 2027-02-01 --link entries/commitments/renew-passport
mnemosyne-cli upcoming --link entries/commitments/renew-passport.md
mnemosyne-cli finish 1f3a9c2e7b6d4a10
```

**Upgrading.** Earlier builds kept dates on entries: `due` on commitments and `remind` (with `remind_until`) on routines. At start the server moves them: each live entry with a `due` date, not marked `completed`, gets a deadline linked to it; each with a `remind` schedule (not past `remind_until`) gets a repeating reminder linked to it, in your time zone; the fields are removed in one commit, "Move due dates and schedules from entries into reminders". Inbox proposals keep their `due` until accepted; archived entries are left as they are.

### Your reminder settings

Set reminders up under **Settings** in the web UI or with `mnemosyne-cli notify`. Until you save settings, you get no deadline notices. The days before, due date and overdue settings apply to deadlines only.

| Setting | Meaning | Default |
|---|---|---|
| Send me reminders | On or off | On once you save |
| Deliver through | Channels you created, such as `journal` or `phone`. None: reminders are only listed on the Reminders page | none |
| Days before | Tick the days before a deadline to be reminded (up to 8) | 1 day |
| On the due date | Remind on a deadline's day itself | yes |
| Overdue: repeat every | After a deadline, remind again every N days; `0` reminds once | 7 |
| Overdue: stop after | Stop overdue notices N days after the deadline | 90 |
| Time of day | Local time, `HH:MM` | 09:00 |
| Time zone | Picked from the list of time zones | UTC (the web UI suggests your browser's) |

```bash
mnemosyne-cli notify show
mnemosyne-cli notify set --enable --channel journal --lead-days 7,1 --at 09:00 --timezone Asia/Yerevan
mnemosyne-cli notify set --overdue-every 3 --overdue-horizon 30
mnemosyne-cli notify set --no-channels
mnemosyne-cli notify set --disable
```

### How reminders are sent

| Kind | Example |
|---|---|
| Once | "Check the oven" in 10 minutes; "Call Anna" at 18:30 |
| Repeating | "Stand-up" every weekday at 9:45; "Water the plants" on Saturdays at 9:00, linked to `entries/routines/water-the-plants.md` |
| Deadline | "Renew passport" by 2027-02-01 |

The scheduler wakes at the next moment something is due, and at least every few minutes (you set the interval), so a reminder set for 14:30 arrives at 14:30. For each open deadline it works out the notice due now: one of the days before, the day itself, or an overdue repeat, each opening at your delivery time in your time zone. A repeating reminder fires at its times in its time zone. Each reminder is recorded once and sent to each of your channels. If the server was down, you get one catch-up reminder for the latest slot or firing, not a backlog; a reminder more than the give-up age late is listed but not pushed.

A failed delivery is retried on later ticks up to the attempt limit; a reminder older than the give-up age is abandoned. Sent reminders are kept for 90 days.

**Message text** looks like `Due in 3 days (2027-02-01): Renew passport [entries/commitments/renew-passport.md]`, or `Reminder: Check the oven` (with the linked entry in brackets when there is one). `Scheduled: …` appears only in notices from earlier builds.

### Setting reminders

In the web UI, **Reminders → Set a reminder**: a message, and when:

- **After a wait:** `10m`, `1h30m`, `2d`, `1w`, or a quick button (10 min to 1 day).
- **At a time:** a date and time in your browser's time zone.
- **Repeating:** every day, every weekday, every week on a day, every month on a day, at a time; or a cron line (`minute hour day-of-month month day-of-week`, such as `45 9 * * MON-FRI`).
- **By a date (deadline):** a date, today or later (see [Deadlines](#deadlines)).

Optionally it is about an entry (**About an entry**), which then appears as a link; an entry's page lists its reminders and has **Add a reminder**, already linked. **Coming up** lists everything to come, overdue deadlines first, then soonest first, with **Done** (finished for good: a deadline met, a schedule stopped) and **Cancel**. **Sent** lists what was sent, with **Snooze 10 min** (it comes back, as a new reminder) and **Done** (no more delivery attempts).

```bash
mnemosyne-cli remind "Check the oven" --in 10m
mnemosyne-cli remind "Call Anna" --at 2026-12-16T18:30
mnemosyne-cli remind "Stand-up" --cron "45 9 * * MON-FRI" --timezone Asia/Yerevan
mnemosyne-cli remind "Read this again" --in 3d --link entries/decisions/use-turso
mnemosyne-cli remind "Renew passport" --due 2027-02-01
mnemosyne-cli upcoming
mnemosyne-cli upcoming --link entries/decisions/use-turso.md
mnemosyne-cli finish 1f3a9c2e7b6d4a10
mnemosyne-cli cancel-reminder 1f3a9c2e7b6d4a10
mnemosyne-cli reminders                      # sent, with their ids
mnemosyne-cli snooze 9a8b7c6d5e4f3a2b --in 30m
mnemosyne-cli done 9a8b7c6d5e4f3a2b
```

Times without an offset are read in the time zone you give, or else your own (from your reminder settings). A reminder is at least a minute and at most a year away; at most 500 may wait at once. Reminders go to the channels you name, or else your reminder channels; reminders set for a time fire even when reminders are switched off in your settings (deadline notices do not). AI agents can set them too, with the MCP `set_reminder` tool.

### Telegram bot

`mnemosyne-telegram` is a service of its own: a client of `mnemosyne-server`'s REST API with its own page and API. The main service knows nothing about chats; it only sends reminders to the bot through an ordinary `webhook` channel.

```bash
mnemosyne-telegram \
  --url http://127.0.0.1:8080 \
  --listen 127.0.0.1:8082 \
  --state-dir /var/lib/mnemosyne-telegram
```

Everything else is set on its page, `http://127.0.0.1:8082/` (with the NixOS module, at `services.mnemosyne.telegram.listenAddress`):

1. **Sign in with the owner token.** The bot checks it with the service and keeps it to act with. After the owner token is replaced, sign in with the new one and the bot uses that.
2. **Bot token.** Paste the token from @BotFather; Telegram checks it and the page shows the bot's `@name`. Replace or remove it there; without one the bot does not answer.
3. **Pair a chat.** **Pair a chat** shows a one-time code (15 minutes); send `/link CODE` to the bot in a private chat. The page lists paired chats with **Unlink**. Five wrong codes make a chat wait 15 minutes.
4. **Conversation.** How many recent messages the assistant is sent (2–60, default 30) and after how many idle hours a conversation starts over (1–168, default 6).
5. **Model.** The model the bot talks with: add a provider (an OpenAI-compatible server such as llama.cpp or Ollama, with its base URL including `/v1`, or Anthropic, with an API key, sealed like the bot's other secrets) and list one or more of its models; the first answers and the next only when it fails. **Test** checks they answer. The bot then runs the assistant itself, with the same prompt and the same tools, called over MCP with the owner token. Without a model of its own the bot asks the service's assistant (`agent` route). The model must support tool calling (Claude does; for llama.cpp start `llama-server --jinja`), and everything said in the chat, and what the assistant reads from the vault, goes to its provider.
6. **Instructions.** Your own instructions for the bot's model, added after the built-in prompt (shown under **Built-in prompt**). Without them it uses the service's assistant instructions (see [Instructions](#instructions)). They apply only to the bot's own model; when the service's assistant answers, the service's instructions do. `GET` / `PUT /api/v1/instructions` (`{"instructions": … or null}`).
7. **Reminders.** **Send reminders here** creates (or updates) the service's `webhook` channel `telegram`, pointing at the bot's `/reminders` with its push secret, and adds it to your reminder channels. Each reminder goes to every paired chat.

The bot keeps its state in its state directory: `state.json`, with its Telegram token, the owner token and the push secret sealed (AES-256-GCM) under `master.key` next to it; both files are readable by the bot's user only. A state file from an earlier version is read as it is: its chats stay paired and the owner token they held becomes the bot's. `--bot-token-file` and `--push-secret-file` are optional and only taken over when the bot has none of its own yet, so a deployment that passed them keeps working.

Its API, under `/api/v1/` with the owner token as bearer token:

| Method | Path | What it does |
|---|---|---|
| `GET` | `/status` | Whether the service and Telegram are reachable, the bot's `@name`, how many chats are paired, the reminder URL |
| `PUT` / `DELETE` | `/telegram/token` | Set (`{"token": …}`, checked with Telegram) or remove the Telegram token |
| `GET` | `/chats` | Paired chats: `chat_id`, `label`, `linked_at` |
| `DELETE` | `/chats/{chat_id}` | Unpair a chat |
| `POST` | `/pairing-codes` | A one-time pairing code and when it expires |
| `GET` / `PUT` | `/settings` | `conversation_turns`, `idle_hours` |
| `POST` | `/reminders/connect` | Point the service's `telegram` webhook channel here |
| `GET` | `/model` | Chat adapters, the bot's providers (`has_api_key`, never the key), its model list and whether it `uses` its `own` model or the `server`'s assistant |
| `PUT` / `DELETE` | `/model/providers/{name}` | Add or change (`adapter`, `base_url`, `api_key`: `{"set": …}` or `"clear"`, absent keeps it, `timeout_seconds`: `null` waits as long as needed, `options`) or remove a provider (409 while a model uses it) |
| `GET` | `/model/providers/{name}/models` | The models the provider offers |
| `PUT` | `/model/routes` | `{"routes": [{"provider", "model", "max_output_tokens"?, "reasoning_effort"?}]}` in fallback order; empty uses the service's assistant |
| `POST` | `/model/test` | A one-word answer from the bot's model |

Voice messages, audio and files sent to a paired chat go to Mnemosyne as they are (see [Any file](#7-ingesting-sources)): the bot answers with the transcript of a voice message, and later with what extraction proposed. Telegram lets bots download files of at most 20 MB. Voice messages need a model routed to `transcribe`.

In a paired chat, plain messages are a conversation with the assistant (see [The assistant](#the-assistant)); `/new` starts a new one, `/capture TEXT` sends a note straight to extraction, `/inbox` lists proposals with **Accept** / **Reject** buttons, `/reminders` (or `/tasks`) lists what is coming with **Done** and **Cancel** buttons, pushed reminders come with **Done** and **Snooze** (**Done** on a deadline's notice meets it), `/search WORDS` searches, `/status` (or `/whoami`) says whether the bot reaches the service and reminders are on, and `/unlink` makes the bot forget the chat.

### The assistant

The assistant talks with you in plain language in the Telegram bot, the web UI's **Assistant** view and `mnemosyne-cli chat`, using the `agent` model route (or `chat` when `agent` is empty; the Telegram bot may use [a model of its own](#telegram-bot)). It searches and reads the vault before answering about your people, projects and plans, and says so when the vault has nothing. What you tell it to keep it proposes with `remember`, attributed as stated by you, so it waits in the inbox for your review. It reviews the inbox (accept, edit, merge, reject) only when you ask it to, and sets, lists, snoozes, finishes and cancels reminders (a deadline is `set_reminder` with `due`), and sends long pasted notes to `ingest`. It has no tools that change, move or delete entries directly, and none for administration.

The server keeps no conversation: each client sends the turns so far (the bot keeps the last 30 per chat in memory, for six idle hours or until `/new`). Each answer may use up to 12 model turns; the reply lists the tools used.

---

## 10. Connecting AI agents (MCP)

AI clients such as Claude Code use the service over MCP (Streamable HTTP) at `/mcp`, with the owner token. There is one token: an agent can do everything you can, so connect only agents you trust with all of your notes.

**1. Configure the client.** For Claude Code:

```bash
claude mcp add --transport http mnemosyne http://127.0.0.1:7810/mcp \
  --header "Authorization: Bearer $(cat /var/lib/mnemosyne/admin.token)"
```

Other MCP clients take the same URL and header, often as JSON:

```json
{
  "mcpServers": {
    "mnemosyne": {
      "type": "http",
      "url": "http://127.0.0.1:7810/mcp",
      "headers": { "Authorization": "Bearer <owner token>" }
    }
  }
}
```

**2. What the agent can do.** The tools:

| Tool | What it does |
|---|---|
| `search` | Search entries |
| `read` | Read an entry and its links |
| `update_entry`, `delete_entry` | Change, rename, archive or delete an entry |
| `remember` | Propose an entry (goes to the inbox, attributed `ai-inferred` unless it says otherwise) |
| `ingest` | Queue a text or transcript for extraction; returns a job at once. Needs a chat model |
| `ingest_jobs`, `ingest_job`, `cancel_ingest_job` | Follow, read and cancel ingest jobs |
| `graph` | Entries and the wikilinks between them |
| `review_inbox` | List or review the inbox; `draft_merge` has the chat model write a merged text |
| `whoami` | Check the token; whether reminders are available, and the entry types `remember` takes |
| `reminder_settings` | Show the reminder settings (no arguments) or change them (any field) |
| `list_reminders` | Sent reminders, and their delivery |
| `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `finish_reminder`, `snooze_reminder`, `reminder_done` | Set reminders and deadlines, what is coming (`link` for one entry's), cancel, finish, snooze and done |
| `admin_overview`, `administer`, `provider_models`, `admin_history` | Configuration |

If the token reaches someone it should not, make a new one (see [Lost or leaked token](#lost-or-leaked-token)) and give it to each client again.

---

## 11. Configuration

You configure the server while it runs. Every surface does the same things:

- **Web UI:** **Admin**, one tab per area: Entry types, Models, Reminders, General, History.
- **CLI:** `mnemosyne-cli admin show`, `mnemosyne-cli admin apply '<json>'`, `mnemosyne-cli admin models <provider>`, `mnemosyne-cli admin history`.
- **REST:** `GET /v1/admin`, `POST /v1/admin/actions`, `GET /v1/admin/providers/{provider}/models`, `GET /v1/admin/history`.
- **MCP:** `admin_overview`, `administer`, `provider_models`, `admin_history`.

Forms show only what fits: an adapter's own fields, the providers that can serve a task; actions that would be refused (removing the last entry type, a provider a route uses) are disabled with the reason. The server refuses them anyway.

Each change is one **action**, such as `{"action": "set_owner_names", "names": ["Khachatur"]}`. The server checks it, builds what it describes (connects the model, sets up the channel), and only then stores it as a new **configuration revision** and puts it in force. A change that cannot work is refused with a reason and nothing is stored. Changes apply immediately, with no restart; requests already running finish with the old configuration.

### Obsidian

Entries are plain Markdown with front matter, so Obsidian can open them. Open the vault (`/var/lib/mnemosyne/vault/`, readable by the `mnemosyne` group) as an Obsidian vault: links such as `[[entries/people/sam]]` resolve there too. Read only: the server is the only writer, and edits made beside it would conflict with its commits.

### Entry types

Entry types are data. A new server starts with ten (below); change, remove or add types in **Admin → Entry types**. A type has:

- **Name** (fixed once created) and **folder** (where accepted entries go, under `entries/`; any name will do). The name `index` is taken: it is the type of the vault's own `index.md`.
- **Description:** shown to you, and given to the model when it extracts entries, so it decides what the model files under the type.
- **Extractable** (default on): extraction from sources may propose it.

A type carries no behaviour: dates and schedules are [reminders](#9-reminders), linked to an entry of any type. Earlier builds' `due_dates` and `schedules` options are dropped from stored settings and refused in new actions.

The starting types: `commitment`, `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept`, `sensitive` (not extractable), and `routine`.

Removing a type keeps existing entries as they are, but new entries cannot use it. The last type cannot be removed. With no extractable type, ingest is unavailable. Changing a type's folder sends new entries to the new folder; old ones stay.

```bash
mnemosyne-cli admin apply '{"action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework"}'
mnemosyne-cli admin apply '{"action": "put_entry_type", "name": "howto", "folder": "howtos", "description": "Step-by-step instructions for recurring tasks"}'
mnemosyne-cli admin apply '{"action": "remove_entry_type", "name": "concept"}'
```

### Models

The service uses models through four **routes**: reading text with a chat model, holding conversations with tools (the assistant), turning text into vectors with an embedding model, and turning speech into text. Each route is set to the **provider** and **model** that serve it; a route with no model is unavailable.

| Route | Used for | Without it |
|---|---|---|
| `chat` | Extracting entries from ingested sources, judging whether a new entry (written or ingested) refines or contradicts existing ones, and drafting merged text on request | Ingest is unavailable; new entries are not checked for contradictions (exact duplicates are still caught) |
| `agent` | The assistant: conversations in the web UI, the Telegram bot, `mnemosyne-cli chat` and `POST /v1/converse`. The model must support tool calling (Claude does; for llama.cpp start `llama-server` with `--jinja`) | The assistant uses the `chat` models |
| `embed` | Vectors: search by meaning, near-duplicate detection | Search matches words only; only exact duplicates are caught |
| `transcribe` | Speech to text: voice messages and audio files, from the Telegram bot, the Ingest page and `ingest_file`. Any OpenAI-compatible `/audio/transcriptions` server: OpenAI or Groq (`whisper-1`, `whisper-large-v3`), or locally whisper.cpp's `whisper-server` or speaches. Takes a fallback list like `chat` | Audio files are refused |

All of the vault's text goes to these models. For notes you would not send to a hosted service, route them all to local models.

A chat or agent route takes an ordered list: the first model is tried, and when it fails (down, an error status, a refusal, an answer cut short or malformed) the next one answers, and so on; the server log says when it falls back, and extracted entries record the model that actually answered. An embedding route takes exactly one model, because vectors from different models cannot be compared.

Extraction asks a lot of a model: strict JSON and exact quotes from the source. Small local models (around 1–3B parameters) mostly paraphrase their quotes, so their items are dropped; use a 7B model or larger, or a hosted one. Local servers often default to a short context (2,048–4,096 tokens) and silently cut longer input: a part is up to 12,000 characters, so give the model at least 8,192 tokens (`num_ctx` in Ollama, `-c` in llama.cpp).

A provider is reached through an **adapter**. The service itself knows only generic ideas (chat, embeddings, answer length, reasoning effort, vector size); each adapter translates them for one kind of provider and describes what it takes, and the admin forms are built from that description. This build has two adapters:

| Adapter | Serves | Takes |
|---|---|---|
| `openai-compatible` | chat and embeddings | A base URL including the API prefix (required), an optional API key. Works with hosted APIs and local servers such as Ollama (`http://127.0.0.1:11434/v1`), vLLM and llama.cpp |
| `anthropic` | chat | An API key (required), an optional base URL, and its own option `server_fallbacks` |

Settings an adapter does not take are refused, whichever adapter it is. A networked adapter also takes `timeout_seconds`, how long to wait for an answer (default 120), or `no_timeout: true` to wait as long as the model needs, for models on slow hardware (**Wait as long as the model needs** in the web UI); connecting gives up after 30 s either way, so a server that is down is still reported at once. It also takes `max_retries` (default 2, at most 10): connection errors, 408, 429 and 5xx are retried, but a timed-out request is not, since the server is still working on it and a retry would only add to its load.

The model is picked from a list the server asks the provider for (its `/models` listing, with the stored key); for the `embed` task, names with "embed" come first. A provider that cannot be reached, or a model it does not list, can still be typed under **Other…**. From the CLI, `mnemosyne-cli admin models local` prints the same list.

A route names a provider and a model, and may set options the provider's adapter supports: `max_output_tokens` and `reasoning_effort` (`low`, `medium`, `high`, `max`) for chat, `dimensions` for embeddings. Options an adapter does not support, or a task it cannot serve, are refused; in the web UI only fitting providers and options are offered.

API keys entered in the UI or API are stored encrypted (see [Secrets](#secrets)) and never shown again; the overview only says that a key is stored. To replace one, type the new key; to remove it, tick **Remove the stored key**.

Examples:

```bash
# A local server for everything
mnemosyne-cli admin apply '{"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1"}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "chat", "routes": [{"provider": "local", "model": "qwen2.5:14b"}]}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "embed", "routes": [{"provider": "local", "model": "nomic-embed-text"}]}'

# A hosted chat model first, the local one when it fails
mnemosyne-cli admin apply '{"action": "put_model_provider", "name": "cloud", "adapter": "anthropic", "api_key": {"set": "..."}}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "chat", "routes": [{"provider": "cloud", "model": "claude-opus-5-5", "reasoning_effort": "medium"}, {"provider": "local", "model": "qwen2.5:14b"}]}'

# Unroute a route, remove a provider
mnemosyne-cli admin apply '{"action": "route_task", "task": "embed", "routes": []}'
mnemosyne-cli admin apply '{"action": "remove_model_provider", "name": "local"}'
```

Changing **embed** re-indexes the vault with the new model, since old and new vectors cannot be compared. Routes saved under earlier task names are read as the new ones: `extract` as `chat` (or `conflict_check`, if only that was set); `summarize` was never used and is dropped. Earlier versions had a built-in `hashing` embedder; a server updated from one drops that provider and its route on start, so search matches words until you route `embed` to a real model. A provider cannot be removed while a route uses it.

<a id="reminders-1"></a>
### Instructions

You can add your own instructions to the models' prompts, one text for the **assistant** and one for **extraction** (Admin → Instructions, or the action `set_instructions`). They are added after the built-in prompt, which always holds: instructions cannot turn off the fenced source text, the verbatim quotes, the inbox review or the assistant's tool set. Use them for what the built-in prompt cannot know:

- Assistant: the language and tone to answer in, how to call you, what to look up first, habits ("when I mention a meeting, ask whether to set a reminder").
- Extraction: what to leave out ("skip small talk and links"), how to spell names ("write Armenian names in Latin letters"), what matters to you.

The page shows the built-in prompts as they read now, under **Built-in prompt**. At most 8000 characters each. The Telegram bot, when it has a model of its own, may have its own assistant instructions (set on its page); without them it uses these.

### Reminders

**Schedule:** how often the scheduler ticks (default 300 seconds), how many delivery attempts a reminder gets per channel (5), and after how many hours an undelivered reminder is abandoned (24). A new interval applies at once.

**Channels** are what you choose from in your reminder settings:

- `log`: writes `reminder: <message>` to the server log (`journalctl -u mnemosyne`).
- `webhook`: POSTs JSON to a URL, with an optional bearer token sent as `Authorization: Bearer …` (stored encrypted). The body is `{"event": {…}, "message": "Due today (2027-03-10): …"}`, where `event` holds the event id, the entry path, title, a deadline's date and `deadline_id`, kind (`upcoming`, `due_today`, `overdue` for a deadline; `manual` for a reminder set for a time; `scheduled` only from earlier builds) and the days until or past the deadline. Any 2xx answer counts as delivered. Point it at something that accepts JSON: the Telegram bot, a Home Assistant webhook automation, an n8n flow, or a small script that forwards `message` to your phone.

```bash
mnemosyne-cli admin apply '{"action": "put_channel", "name": "journal", "kind": "log"}'
mnemosyne-cli admin apply '{"action": "put_channel", "name": "phone", "kind": "webhook", "url": "https://hooks.example.org/mnemosyne", "bearer_token": {"set": "..."}}'
mnemosyne-cli admin apply '{"action": "set_reminder_schedule", "tick_seconds": 60, "max_attempts": 5, "max_delivery_age_hours": 24}'
mnemosyne-cli admin apply '{"action": "remove_channel", "name": "phone"}'
```

Removing a channel abandons pending deliveries to it; your settings keep the name until you change them.

### General

- **Owner names:** the names you go by in sources ("Khachatur", "Kh"), so extraction marks your statements `stated-by-owner`. `--owner` on an ingest adds names for that source only.
- **Git identity:** the name and email on commits the service makes in the vault.
- **Ingestion:** characters per model call, most calls per source, largest source in bytes, the similarity at which an entry counts as a duplicate or goes to the conflict judge, how many existing entries the judge sees, and the confidence below which extracted items are dropped.

```bash
mnemosyne-cli admin apply '{"action": "set_owner_names", "names": ["Khachatur", "Kh"]}'
mnemosyne-cli admin apply '{"action": "set_committer", "name": "Mnemosyne on rogstrix", "email": "mnemosyne@rogstrix"}'
mnemosyne-cli admin apply '{"action": "set_ingest_settings", "settings": {"max_part_chars": 12000, "max_parts": 40, "max_source_bytes": 2000000, "duplicate_similarity": 0.95, "related_similarity": 0.75, "max_neighbors": 4, "min_confidence": 0.5}}'
```

`set_ingest_settings` replaces all the values (the example shows the defaults); start from `settings.ingest` in `mnemosyne-cli --json admin show`.

### History

**Admin → History** (or `mnemosyne-cli admin history`) lists configuration revisions, newest first, each with a summary of the change.

### Secrets

API keys and webhook tokens entered through the admin API are encrypted (AES-256-GCM) with the key in `/var/lib/mnemosyne/master.key` and stored in `config.turso`. They are never returned by any API. Keep `master.key` with your backups: without it, stored secrets cannot be read and must be entered again (everything else still works).

### Two changes at once

If two clients change the configuration at the same moment, the second change is checked against the revision it started from and refused with a conflict (HTTP 409) instead of overwriting the first. Reload and try again.

---

## 12. Running the service

### Where things are

Everything lives in the state directory, `/var/lib/mnemosyne` on the NixOS host:

| Path | Contents | Back up? |
|---|---|---|
| `vault/` | The git repository of entries | Yes |
| `config.turso` | Configuration revisions and encrypted secrets | Yes |
| `master.key` | Key for the stored secrets | Yes, keep it private |
| `notify.turso` | Reminder settings, the reminder log | Yes |
| `jobs.turso` | The ingest queue: sources waiting to be read, and finished jobs for 90 days | Yes, to keep queued work |
| `raw/` | Archived originals of ingested sources | Yes |
| `admin.token` | The owner token | Optional: a new one can be made |
| `index.turso` | Search index | No: rebuilt from the vault |

### Backups

Stop the service so the databases are consistent, copy the directory, start it again:

```bash
sudo systemctl stop mnemosyne
sudo tar -C /var/lib -czf mnemosyne-$(date +%F).tar.gz mnemosyne
sudo systemctl start mnemosyne
```

To restore, stop the service, put the directory back (owned by `mnemosyne:mnemosyne`), and start it. If `index.turso` is missing or out of date, it is rebuilt at start.

The vault is an ordinary git repository, so you can also clone or push it elsewhere as a copy. Do not edit it by hand while the service runs: the service is its only writer, and edits behind its back skip validation and review.

### Logs

```bash
journalctl -u mnemosyne -f       # server: startup, configuration problems, reminders, scheduler errors
journalctl -u mnemosyne-web -f   # web UI
```

### Updating

On the NixOS host the service comes from the Mnemosyne repository:

```bash
cd /etc/nixos && nix flake update mnemosyne && sudo nixos-rebuild switch --flake .#rogstrix
```

Database migrations run automatically at start. Configuration and data are kept.

### Upgrading from a multi-space build

Earlier builds kept one git repository per space under `spaces/` and had users, roles and tokens in `policy.turso`. On its first start, this build upgrades the state directory:

- If `spaces/` holds exactly one repository, it is moved to `vault/`, and links that named its space (`[[private/people/sam]]`) become plain paths (`[[people/sam]]`) in one commit.
- If `spaces/` holds several repositories, the server refuses to start. Merge them into one by hand first (move the entries of all but one into it, commit, and remove the others from `spaces/`), then start again.
- The configuration converts by itself: the owner names of all former spaces are kept, `private_chat` and `private_embed` routes (when set) take the place of `chat` and `embed`, and space, people and token settings are dropped.
- The search index is rebuilt. Recorded reminders are re-keyed, so nothing already sent fires again; the reminder settings saved by a user become the owner's. The ingest queue is made anew, which drops earlier jobs and their history.
- `policy.turso` is no longer used; delete it when you like. Only the token in `admin.token` works (the earlier bootstrap admin token, if the file still holds it); every other earlier token stops working.
- Telegram chats stay paired; sign in once on the bot's page with the owner token so the bot acts with it.
- Archived copies of merged proposals (archived entries with `merged_into`) are removed in one commit: a merge now removes the proposal, and their content already lives in the entries they were merged into. Rejected proposals stay in `archive/`.

### Upgrading to the `entries/` layout

Earlier builds kept type folders at the vault's root, beside `inbox/` and `archive/`. On its first start, this build moves them, in one commit ("Move N entries under `entries/`…"):

- Every entry outside `inbox/`, `archive/inbox/` and `entries/` moves under `entries/` (`people/sam.md` becomes `entries/people/sam.md`); archived ones move to `archive/entries/…`.
- Links (`[[people/sam]]` becomes `[[entries/people/sam]]`) and path fields (`refines`, `conflicts_with`, `contested_by`, a proposal's target path) are rewritten to the new paths; reminders linked to a moved entry follow it.
- Files that are not entries stay where they are, and emptied folders are removed. Starting again changes nothing.

### Lost or leaked token

To make a new owner token (the old one stops working at once):

```bash
sudo systemctl stop mnemosyne
sudo -u mnemosyne mnemosyne-server --state-dir /var/lib/mnemosyne reset-admin-token
sudo systemctl start mnemosyne
cat /var/lib/mnemosyne/admin.token
```

Then give the new token to every client: sign in to the web UI again, update `MNEMOSYNE_TOKEN` or the token file for the CLI, the MCP settings of your agents, and link Telegram chats again.

---

## 13. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "That token was not accepted" / HTTP 401 | The token is not the current owner token (mistyped, or replaced with `reset-admin-token`). Use the one in `admin.token`; check with `mnemosyne-cli whoami` |
| A menu item is missing in the web UI | The server does not offer it: **Reminders** needs reminders to be configured |
| "Not available on this server: no model is routed for task `chat`" | Route it in **Admin → Models** |
| A configuration change is refused with "bad request" | It could not be put to use; the message says why (a provider without its key, a task routed to a provider that cannot serve it, a webhook without a URL) |
| HTTP 409 on a configuration change | Something else changed the configuration meanwhile; reload and retry |
| A red banner in **Admin**: "could not use part of its configuration at startup" | Something stored no longer works (a provider key environment variable missing). The server started without it; fix it from **Admin** |
| The server refuses to start: "found N space repositories" | A state directory from a multi-space build with several spaces. Merge them into one (see [Upgrading from a multi-space build](#upgrading-from-a-multi-space-build)) |
| No reminders | Check, in order: **Reminders → Coming up** lists it (a deadline until it is done); your **Settings** have reminders on, a channel chosen, and the right time zone and time of day; that channel exists in **Admin → Reminders**; **Reminders** shows the reminder and its delivery state; `journalctl -u mnemosyne` for errors |
| Search misses obvious matches by meaning | No **embed** route: search matches words only. Route `embed` to an embedding model, such as `nomic-embed-text` on a local Ollama |
| "contains what looks like a … key; remove it" when writing or ingesting | The text contains an API key or private key. Remove it; the service will not commit secrets |
| Ingest says "already ingested" | That exact text was ingested before. Tick **Extract again** / `--force` to extract anyway |
| The web UI says it cannot reach the server | `systemctl status mnemosyne`; the web UI forwards to the URL in `services.mnemosyne.web.upstream` |

---

## 14. Reference

### REST API

All endpoints except `/healthz` need `Authorization: Bearer <owner token>`. Every list (search hits, inbox items, reminders, ingest jobs, configuration history) comes in pages: send `limit` (1 to 500; each list has its own default) and `offset` (from 0, at most 10 000), and the answer carries `page: {offset, limit, next_offset}`, where `next_offset` is absent on the last page. Errors are `{"code": "...", "error": "..."}` with HTTP 400 (including a body that does not fit the request: an unknown field, a field that does not belong with the others, a value out of range; the message names it), 401, 404, 409, 503 (not configured) or 502 (model provider failed).

| Method | Path | Body or query | Purpose |
|---|---|---|---|
| `GET` | `/healthz` | | Liveness |
| `GET` | `/v1/session` | | Checks the token: `reminders_available` and the `entry_types` |
| `POST` | `/v1/converse` | `messages`: `[{role: user\|assistant, text}]`, oldest first, the last the owner's, at most 60 | The assistant's answer: `reply`, and the `actions` (tools) it used. The server keeps no conversation between calls |
| `POST` | `/v1/search` | `query`, `entry_types`, `include_inbox`, `include_archived`, `as_of_date`, `limit`, `offset` | Search |
| `GET` | `/v1/entries/{path}` | | Read an entry and its links (`links` maps each link as written to the entry path it leads to) |
| `PATCH` | `/v1/entries/{path}` | `path`, `title`, `entry_type`, `body`, `status`, `stale_after`, `attribution`, `author`, `sources`, `extra` | Change an entry (not an inbox proposal, not `index.md`): fields left out stay, `null` removes an optional one, `extra` values set your own fields and `null` removes them. A new `path` renames or moves it: every link and path reference to it is rewritten and its reminders follow, in one commit. A new `path` must be inside `entries/` (`archive/entries/` when archived). `status: archived` moves it under `archive/`, `active` brings it back. Answers `previous_path`, `path`, `status`, `relinked`, `reminders_moved` |
| `DELETE` | `/v1/entries/{path}` | | Delete an entry (git history keeps it); `dangling_links_from` lists entries whose links now lead nowhere |
| `GET` | `/v1/inbox` | `limit`, `offset` | List the inbox |
| `POST` | `/v1/inbox` | `entry_type`, `title`, `body`, `attribution`, `sources`, `target_path`, `stale_after`, `due` (a deadline set on accept), `extra` | Propose an entry (201, or 200 with `outcome: duplicate`) |
| `POST` | `/v1/inbox/review` | `inbox_path`, `decision`, and only what that decision takes: `accept`/`edit`: `destination_path`, `title`, `body`, `entry_type`, `stale_after` (an edit changes at least one); `merge`: `merge_into`, `body`; `reject`: nothing | Review a proposal |
| `POST` | `/v1/inbox/merge-draft` | `inbox_path`, `merge_into` | The chat model's draft of the merged `body` (and `drafted_by`); changes nothing |
| `POST` | `/v1/ingest` | `source_kind`, `source_reference`, `format`, `content`, `captured_at`, `owner_names`, `force` | Queue a source; answers 202 with the job |
| `GET` | `/v1/ingest/jobs` | `limit`, `offset` | Ingest jobs, newest first |
| `GET` | `/v1/ingest/jobs/{job_id}` | | One job: state, progress, report or error |
| `DELETE` | `/v1/ingest/jobs/{job_id}` | | Cancel a queued job, or stop a running one after its part |
| `GET` | `/v1/graph` | `include_inbox`, `include_archived` | The knowledge graph: `nodes` (`id` is the entry path; `missing` for links to nothing, named by the link target), `edges` (`source` and `target` of each link), `truncated` past 5000 nodes |
| `GET` | `/v1/notifications/preferences` | | The reminder settings and the available channels |
| `PUT` | `/v1/notifications/preferences` | any of `enabled`, `channels`, `lead_days`, `remind_on_due_date`, `overdue_repeat_days`, `overdue_horizon_days`, `deliver_at`, `timezone` | Change them |
| `GET` | `/v1/reminders` | `limit`, `offset` | Sent reminders, with delivery states and `event_id` |
| `POST` | `/v1/reminders` | `message`, one of `in` / `at` / `cron` / `due` (a deadline, `YYYY-MM-DD`), `timezone?` (not with `due`), `link?` (an entry path), `channels?` | Set a reminder (201) |
| `GET` | `/v1/reminders/upcoming` | `link?` (an entry path), `limit`, `offset` | Reminders to come and open deadlines, overdue first: `source` (`set` or `deadline`), `repeat` (`once`, `deadline` or the cron line), `due` |
| `POST` | `/v1/reminders/upcoming/{reminder_id}/done` | | Finish a reminder for good (a deadline met, a schedule stopped) |
| `DELETE` | `/v1/reminders/upcoming/{reminder_id}` | | Cancel a reminder |
| `POST` | `/v1/reminders/{event_id}/snooze` | `in?` (default `10m`) | Bring a sent reminder back later |
| `POST` | `/v1/reminders/{event_id}/done` | | Mark a sent reminder done; for a deadline's notice, the deadline is met |
| `GET` | `/v1/admin` | | The configuration, stored secret names (never secrets), problems, and the choices the actions accept |
| `POST` | `/v1/admin/actions` | one action (below) | Make a change |
| `GET` | `/v1/admin/providers/{provider}/models` | | The models the provider offers, asked of it with its stored key |
| `GET` | `/v1/admin/history` | `limit`, `offset` | Configuration revisions |

### Admin actions

Fields marked `?` are optional. Secrets are sent as `{"set": "value"}` to set or replace, or `"clear"` to remove; leave the field out to keep what is stored.

| Action | Fields |
|---|---|
| `put_model_provider` | `name`, `adapter`, and what that adapter takes: `base_url?`, `api_key?`, `timeout_seconds?` or `no_timeout?: true`, `max_retries?`, `options?` (`{key: true/false}`) |
| `remove_model_provider` | `name` |
| `route_task` | `task` (`chat`, `agent`, `embed`, `transcribe`), `routes`: a list of `{provider, model, max_output_tokens?, reasoning_effort?, dimensions?}` in the order to try them (at most one for `embed`; none to unroute) |
| `put_channel` | `name`, `kind`: `log` (nothing else) or `webhook` with `url`, `timeout_seconds?`, `bearer_token?` |
| `remove_channel` | `name` |
| `set_reminder_schedule` | at least one of `tick_seconds`, `max_attempts`, `max_delivery_age_hours` (each 1 or more) |
| `set_ingest_settings` | `settings`: `{max_part_chars, max_parts, max_source_bytes, duplicate_similarity, related_similarity, max_neighbors, min_confidence}` |
| `set_committer` | `name`, `email` |
| `set_owner_names` | `names`: the names the owner goes by in sources |
| `set_instructions` | `task`: `assistant` or `extraction`, `text?` (at most 8000 characters; left out, the instructions are cleared) |
| `put_entry_type` | `name`, `folder`, `description`, `extractable?` (default true) |
| `remove_entry_type` | `name` (not the last type) |

Every field is checked when the request is read: names must be lowercase identifiers, URLs absolute `http(s)://`, emails real addresses, numbers in range, and combinations that cannot work (an option the chosen kind does not take, a webhook without a URL) are refused with a 400 that names the field. Nothing is stored.

The answer is `{"summary": "...", "revision": 7}` (the new configuration revision).

### MCP tools

`converse` (the assistant), `search`, `read`, `update_entry` (the entry is `path`, a rename is `new_path`), `delete_entry`, `remember`, `ingest`, `ingest_jobs`, `ingest_job`, `cancel_ingest_job`, `graph`, `review_inbox`, `whoami`, `reminder_settings`, `list_reminders`, `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `finish_reminder`, `snooze_reminder`, `reminder_done`, `admin_overview`, `provider_models`, `administer` (takes one admin action), `admin_history`. The endpoint is `POST /mcp` with the owner token; `tools/list` describes each tool's arguments.

### CLI commands

List commands (`search`, `inbox list`, `reminders`, `upcoming`, `ingest-jobs`, `admin history`) take `--limit` and `--offset`; when more follow, they end with `More: add --offset N`. In the web UI every list has **Previous** and **Next** under it.

| Command | Purpose |
|---|---|
| `mnemosyne-cli whoami` | Check the token; whether reminders are available, and the entry types |
| `mnemosyne-cli chat [MESSAGE…]` | Ask the assistant one question, or without one talk line by line (an empty line ends) |
| `mnemosyne-cli search <query> [--type T]… [--include-inbox] [--include-archived] [--as-of D] [--limit N]` | Search |
| `mnemosyne-cli read <path>` | Read an entry |
| `mnemosyne-cli edit <path> [--title …] [--type …] [--body …\|--body-file …] [--status …] [--stale-after …] [--attribution …] [--author …] [--source …]… [--extra KEY=VALUE]… [--unset KEY]…` | Change an entry; `--clear-<field>` removes an optional field |
| `mnemosyne-cli mv <path> <new-path>` | Rename or move an entry; links and reminders follow |
| `mnemosyne-cli rm <path>` | Delete an entry |
| `mnemosyne-cli remember --type T --title … --body … [--attribution A] [--source X]… [--target-path P] [--stale-after D] [--due D] [--extra KEY=VALUE]…` | Propose an entry; `--due` is a deadline set on accept |
| `mnemosyne-cli ingest [FILE or -] [--format text\|markdown\|chat-json] [--owner NAME]… [--source-kind K] [--source-reference R] [--captured-at TIME] [--force]` | Queue a source; prints the job id |
| `mnemosyne-cli ingest-jobs`, `ingest-job ID`, `cancel-ingest ID` | Follow, read and cancel ingest jobs |
| `mnemosyne-cli inbox list` | List the inbox |
| `mnemosyne-cli inbox accept <inbox-path> [--destination P] [--title …] [--body …] [--type T] [--stale-after D]` | Accept, optionally with edits |
| `mnemosyne-cli inbox edit <inbox-path> [same options]` | Edit, keep in the inbox |
| `mnemosyne-cli inbox merge <inbox-path> --into P [--body …]` | Merge into an entry |
| `mnemosyne-cli inbox draft-merge <inbox-path> --into P` | Print the chat model's merged text; changes nothing |
| `mnemosyne-cli inbox reject <inbox-path>` | Reject |
| `mnemosyne-cli graph [--include-inbox] [--include-archived]` | The knowledge graph, as `source -> target` lines (`--json` for all of it) |
| `mnemosyne-cli reminders [--limit N] [--offset N]` | Sent reminders |
| `mnemosyne-cli remind MESSAGE (--in W | --at T | --cron C | --due D) [--timezone Z] [--link path] [--channel C]…` | Set a reminder |
| `mnemosyne-cli upcoming [--link path]`, `finish ID`, `cancel-reminder ID`, `snooze EVENT [--in W]`, `done EVENT` | What is coming; finish, cancel, snooze, done |
| `mnemosyne-cli notify show` | The reminder settings |
| `mnemosyne-cli notify set [--enable\|--disable] [--channel C]… [--no-channels] [--lead-days 7,1] [--remind-on-due-date true\|false] [--overdue-every N] [--overdue-horizon N] [--at HH:MM] [--timezone TZ]` | Change them |
| `mnemosyne-cli admin show` | Owner names, models, entry types, reminders, git identity |
| `mnemosyne-cli admin apply '<json>'` (or `-` for stdin) | One action |
| `mnemosyne-cli admin models PROVIDER` | The models a provider offers |
| `mnemosyne-cli admin history [--limit N]` | Configuration revisions |

Global options: `--url` (`MNEMOSYNE_URL`), `--token` (`MNEMOSYNE_TOKEN`), `--token-file` (`MNEMOSYNE_TOKEN_FILE`), `--json`.

### Server and web UI

| Program | Options (environment) |
|---|---|
| `mnemosyne-server` | `--state-dir` (`MNEMOSYNE_STATE_DIR`), `--listen` (`MNEMOSYNE_LISTEN`, default `127.0.0.1:8080`); subcommand `reset-admin-token` (writes a new owner token) |
| `mnemosyne-web` | `--listen` (`MNEMOSYNE_WEB_LISTEN`, default `127.0.0.1:8081`), `--upstream` (`MNEMOSYNE_URL`), `--timeout-seconds` (`MNEMOSYNE_WEB_TIMEOUT_SECONDS`, 300), `--max-body-bytes` (`MNEMOSYNE_WEB_MAX_BODY_BYTES`, 26 MiB: room for a 25 MiB file) |
| `mnemosyne-telegram` | `--url` (`MNEMOSYNE_URL`, `http://127.0.0.1:8080`), `--listen` (`MNEMOSYNE_TELEGRAM_LISTEN`, `127.0.0.1:8082`: its page, API and reminder endpoint), `--push-url` (`MNEMOSYNE_TELEGRAM_PUSH_URL`, default `http://<listen>/reminders`), `--state-dir` (`MNEMOSYNE_TELEGRAM_STATE_DIR`, `mnemosyne-telegram`), `--bot-token-file` and `--push-secret-file` (optional, taken over once), `--telegram-api-url` (`MNEMOSYNE_TELEGRAM_API_URL`, `https://api.telegram.org`) |

### NixOS options

| Option | Default | Meaning |
|---|---|---|
| `services.mnemosyne.enable` | `false` | Run the server |
| `services.mnemosyne.listenAddress` | `127.0.0.1:8080` | Server address |
| `services.mnemosyne.extraWritablePaths` | `[]` | Directories outside `/var/lib/mnemosyne` the service may also write to |
| `services.mnemosyne.environmentFile` | `null` | Environment for providers or channels that read a secret from a variable |
| `services.mnemosyne.installCli` | `true` | Install `mnemosyne-cli` and set `MNEMOSYNE_URL` |
| `services.mnemosyne.url` | `http://<listenAddress>` | URL clients on the host use |
| `services.mnemosyne.web.enable` | `false` | Run the web UI |
| `services.mnemosyne.web.listenAddress` | `127.0.0.1:8081` | Web UI address |
| `services.mnemosyne.web.upstream` | `services.mnemosyne.url` | Server URL as seen by the web UI |
| `services.mnemosyne.web.timeoutSeconds` | `300` | Longest API call the web UI waits for |
| `services.mnemosyne.telegram.enable` | `false` | Run the Telegram bot |
| `services.mnemosyne.telegram.listenAddress` | `127.0.0.1:8082` | Reminder push address |
| `services.mnemosyne.telegram.upstream` | `services.mnemosyne.url` | Server URL as seen by the Telegram bot |
| `services.mnemosyne.telegram.botTokenFile` | `null` | Optional: a Telegram token taken over when the bot has none yet (normally set on its page) |
| `services.mnemosyne.telegram.pushSecretFile` | `null` | Optional: a push secret taken over when the bot has none yet, so an existing webhook channel keeps working |
| `services.mnemosyne.telegram.telegramApiUrl` | `https://api.telegram.org` | Telegram Bot API base URL |
