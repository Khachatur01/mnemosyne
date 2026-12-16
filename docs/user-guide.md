# Mnemosyne: User Guide

This guide explains how to set up and use the memory service: storing and finding knowledge, reviewing what agents and imports propose, tracking commitments and reminders, connecting AI agents over MCP, and administering the server. For the design behind it, see [`architecture.md`](architecture.md); for build and development, see the [README](../README.md).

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
9. [Commitments and reminders](#9-commitments-and-reminders)
10. [Connecting AI agents (MCP)](#10-connecting-ai-agents-mcp)
11. [Administration](#11-administration)
12. [Access control in detail](#12-access-control-in-detail)
13. [Running the service](#13-running-the-service)
14. [Troubleshooting](#14-troubleshooting)
15. [Reference](#15-reference)

---

## 1. Ideas you need

**Spaces.** Knowledge is grouped into spaces, such as `private`, `family` or `work`. Each space is its own git repository of Markdown files, and access is granted per space, so a space is the unit of sharing and of privacy. A person sees nothing of a space they are not a member of.

**Entries.** Each piece of knowledge is one Markdown file with a YAML header (the OKF format), for example:

```markdown
---
type: decision
title: 'Winter holiday: Tsaghkadzor'
status: active
sources:
- api:alice
author: alice
attribution: stated-by-owner
reviewed_by: alice
---
Decided on 2026-11-30 to go skiing. Ask [[people/sam]] about the cabin.
```

Every entry has a **type** from the list the admin keeps. A new server starts with `commitment`, `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept` and `sensitive`; the admin may change or remove any of them and add others (see [Entry types](#entry-types)). A type with **due dates** makes its entries commitments: they can have a due date and an assignee, be completed, and get reminders. The type chooses the folder an entry goes to (`commitments/`, `decisions/`, `people/`, …). `[[wikilinks]]` link entries to each other. Write them in full, space first: `[[home/people/sam]]`, `[[family/people/sam]]`. You may type a short link, such as `[[people/sam]]` or a bare name like `[[sam]]`, and it means the entry's own space: the server stores every link in full when it saves the entry (when you propose it, and again when it is accepted, edited or merged). Links in entries written by older versions are written in full once, when the server starts. A link into a space shows only to people who may read that space; to everyone else it is plain text, and it never appears in their link lists, backlinks or graph.

**Review first.** Nothing becomes trusted knowledge on its own. New entries, whether typed by you, proposed by an AI agent or extracted from an imported chat, land in the space's **inbox**. A person with the right role then accepts, edits, merges or rejects them.

**Lifecycle.** An entry's `status` is one of:

| Status | Meaning |
|---|---|
| `inbox` | Proposed, waiting for review. Hidden from search unless asked for |
| `active` | Reviewed and trusted |
| `contested` | Contradicted by another accepted entry; both are kept and point at each other |
| `stale` | Past its `stale_after` date; ranked lower until checked again |
| `archived` | Rejected or retired; kept for history, hidden unless asked for |

**Provenance.** Every entry records where it came from (`sources`), who wrote it (`author`), and its **attribution**: `stated-by-owner` (you said it), `stated-by-other` (someone else said it) or `ai-inferred` (a model concluded it). Entries extracted from a source also carry the verbatim `quotes` that support them.

**People, agents and tokens.** Everyone who uses the service is a **principal**: a **user** (a person) or an **agent** (an AI client such as Claude Code). A principal has a **role** in each space they belong to. They sign in with a **token**, a secret string that allows a chosen set of **operations** in chosen spaces. What a request may do is the overlap of the token's operations and the principal's role in that space. Users can be **admins**, who configure the server.

**Everything is in git.** The service is the only writer of the space repositories, and every change is a commit. You can read the repositories with any git or Markdown tool, and the history shows who changed what.

---

## 2. First start

### On the NixOS host

The service runs as two systemd units: `mnemosyne` (the server) and `mnemosyne-web` (the web UI). After `sudo nixos-rebuild switch`:

```bash
systemctl status mnemosyne mnemosyne-web
journalctl -u mnemosyne -f              # server log, including reminders sent to the journal
```

On its first start the server creates a user called `admin` and writes that user's token to `/var/lib/mnemosyne/admin.token`. The file is readable by the `mnemosyne` group. Your account is in that group, but group membership only applies after you log in again; until then use `sudo`:

```bash
cat /var/lib/mnemosyne/admin.token          # after logging in again
sudo cat /var/lib/mnemosyne/admin.token     # before that
```

### Standalone

```bash
mnemosyne-server --state-dir ~/mnemosyne-state --listen 127.0.0.1:8080
mnemosyne-web --listen 127.0.0.1:8081 --upstream http://127.0.0.1:8080
```

The server prints where it wrote the admin token.

### Setup checklist

Open the web UI, paste the admin token, and go to **Admin**:

1. **Spaces → Add a space.** Give it an id such as `private`. Its repository is created under the state directory, and you become its owner. If repositories already existed in `/var/lib/mnemosyne/spaces/` when the server first started, they were adopted as spaces automatically.
2. **Models → Add a provider.** For search that understands meaning, add an `openai-compatible` provider (a local Ollama at `http://127.0.0.1:11434/v1`, or a hosted API) and route **embed** to one of its embedding models, such as `nomic-embed-text`. To extract entries from pasted text you also need a chat model for **chat** (see [Models](#models)). Without any model, search still matches words and exact duplicates are still caught.
3. **Reminders → Add a channel.** Add `journal` of kind `log` to see reminders in the server log, or a webhook (see [Reminders](#reminders-1)).
4. **People → Add a person or agent** for everyone else who will use the service, then give them a role in a space (**Spaces → Add member**) and a token (**Tokens → Issue a token**).
5. Optionally make your own user an admin and stop using the bootstrap `admin` user: add yourself in **People** with **Admin** ticked, issue yourself a token with **Everything**, sign in with it, then revoke the `admin` token.

Each step takes effect at once; no restart is needed.

---

## 3. The web UI

Sign in with a token. Tick **Keep me signed in on this device** to remember it in this browser; otherwise it lasts until the tab closes. The menu shows only what your token and roles allow.

| Page | What you do there |
|---|---|
| **Search** | Find entries by words and meaning. Filter by space and type; include inbox or archived entries |
| *Entry* (from any link) | Read an entry: rendered Markdown, metadata, sources, links to and from it. Commitments get **Mark done** / **Reopen** |
| **Graph** | Entries as dots and their [[wikilinks]] as lines, like Obsidian: colours by type (click a type to hide it), bigger dots for more links, dashed dots for links to entries not written yet. With **Archived** on, a merged inbox proposal is joined to the entry it went into by a dashed line. Drag, scroll to zoom, hover to light up an entry's neighbours, click to open it. **Show in the graph** on an entry draws its neighbourhood 1 to 3 links deep |
| **Inbox** | Review proposals in a space: accept, edit, merge, reject. Shows source quotes, the model's confidence, and contradictions |
| **Commitments** | Open commitments, soonest due first, with "in 3 days" / "2 days overdue". Mark them done |
| **Remember** | Write an entry. It goes to the inbox |
| **Ingest** | Paste text or pick a file; a model proposes entries from it |
| **Reminders** | Reminders sent to you and how each was delivered |
| **Settings** | Who you are, your spaces and permissions, and your reminder settings |
| **Admin** | For admins: spaces, people, roles, tokens, entry types, models, reminder channels, general settings, history and audit log |

Forms offer choices instead of free text wherever the set is known (entry types, people, roles, spaces, time zones, reminder days), and actions that would be refused are disabled with the reason beside them. The server checks everything again.

---

## 4. The command line

`mnemosyne-cli` does everything the web UI does. Point it at the server and a token:

```bash
export MNEMOSYNE_URL=http://127.0.0.1:7810          # set for you on the NixOS host
export MNEMOSYNE_TOKEN_FILE=~/.config/mnemosyne/token  # or MNEMOSYNE_TOKEN=mem_...
mnemosyne-cli whoami
```

Prefer `MNEMOSYNE_TOKEN_FILE` or `MNEMOSYNE_TOKEN` to `--token`, which would show the secret in the process list. Add `--json` to any command for the raw API response. `mnemosyne-cli <command> --help` lists every option.

```bash
mnemosyne-cli search "passport" --space private
mnemosyne-cli read private commitments/renew-passport.md
mnemosyne-cli remember --space private --type commitment --title "Renew passport" \
  --body "Before the March trip." --due 2027-02-01
mnemosyne-cli ingest --space private notes.md --format markdown
mnemosyne-cli inbox list private
mnemosyne-cli inbox accept private inbox/renew-passport.md
mnemosyne-cli commitments
mnemosyne-cli complete private commitments/renew-passport.md
mnemosyne-cli notify set --lead-days 7,1 --at 09:00 --timezone Asia/Yerevan --channel journal
mnemosyne-cli reminders
mnemosyne-cli admin show
```

The full list is in [CLI commands](#cli-commands).

---

## 5. Writing knowledge

Write an entry from **Remember** in the web UI, with `mnemosyne-cli remember`, through REST `POST /v1/spaces/{space}/inbox`, or from an AI agent with the MCP `remember` tool. Every new entry goes to the space's inbox first. Exact repeats and near-identical entries are refused at once as duplicates. The entry is saved without waiting for the chat model; the model then compares it with related entries in the background, and the inbox shows if it contradicts or adds to one (until then it says it is still being compared). A check cut short by a restart runs when the server starts again.

| Field | Meaning |
|---|---|
| Space | Where it goes. You need `write_inbox` there |
| Type | One of the types the server offers (Admin → Entry types) |
| Title | Short name; also used to build the file name |
| Text (body) | Markdown. Link other entries with `[[path/to/entry]]` (`.md` optional) or `[[path\|label]]` |
| Due | For types with due dates: `YYYY-MM-DD`. Drives reminders |
| Stale after | A date after which the entry should be checked again; it then ranks lower in search |
| Attribution | `stated-by-owner`, `stated-by-other` or `ai-inferred`. Defaults to `stated-by-owner` for users and `ai-inferred` for agents |
| Sources | Where it came from: URLs, "meeting 2026-12-01", a message id |
| Path | Where the accepted entry should live, such as `people/sam.md`. Default: the type's folder and the title, for example `commitments/renew-passport.md` |

An entry of a type with due dates can also get an **assignee** (web UI field, `--assignee anna`, or `"extra": {"assignee": "anna"}` over REST and MCP): only that person is reminded. Other header fields of your own can be added with `--extra KEY=VALUE` or `extra`.

**Duplicates.** The service checks a new entry against the space. An exact duplicate (same type, title and text) or, with an embedder configured, a near duplicate is not saved: the answer is `duplicate`, naming the entry that already says it. If an existing entry is related, the proposal is marked as **refining** it (consider merging) or **contradicting** it.

**Secrets are refused.** Text containing what looks like an API key (Anthropic, OpenAI, GitHub, GitLab, Slack, AWS, Google) or a private key is rejected, because once committed a secret stays in git history.

---

## 6. Reviewing the inbox

The inbox needs the `review_inbox` operation and a role that grants it (by default `owner` and `editor`). In the web UI, open **Inbox**. Each proposal shows its type, attribution, the model's confidence, who said it (for extracted items), the verbatim source quotes, where it will go when accepted, and warnings:

- **Contradicts …**: it conflicts with existing entries. If you accept it, both it and those entries become `contested` and link to each other through `contested_by`, so neither is silently overwritten.
- **Adds to …**: it refines or repeats an existing entry. Merging is usually better than accepting a second entry.
- **Still being compared**: the chat model has yet to compare an entry you or an agent wrote with related ones; refresh in a moment.

The decisions:

| Decision | Result |
|---|---|
| **Accept** | The entry moves to its destination path with status `active` and `reviewed_by` set to you |
| **Edit…** | Change title, type, destination, stale date or text. **Save, keep in inbox** keeps it for later; **Accept with changes** saves and accepts in one step |
| **Merge…** | Folds the proposal into an existing entry: its text is appended (or replaced by the text you give), sources and quotes are combined, and the proposal is archived with `merged_into` pointing at the target. **Draft merged text** asks the chat model (**private_chat** in a private space) to combine both texts into one, saying each fact once; nothing changes until you check the draft and press **Merge** |
| **Reject** | Moves the proposal to `archive/` with status `archived`. A rejected item is remembered, so the same text is not proposed again |

CLI equivalents:

```bash
mnemosyne-cli inbox list private
mnemosyne-cli inbox accept private inbox/sam-moved.md --destination people/sam.md --title "Sam"
mnemosyne-cli inbox edit private inbox/sam-moved.md --body "Moved to Gyumri in 2026."
mnemosyne-cli inbox merge private inbox/sam-moved.md --into people/sam.md
# Let the chat model draft the merged text, check it, then merge with it:
mnemosyne-cli inbox draft-merge private inbox/sam-moved.md --into people/sam.md > merged.md
mnemosyne-cli inbox merge private inbox/sam-moved.md --into people/sam.md --body "$(cat merged.md)"
mnemosyne-cli inbox reject private inbox/noise.md
```

---

## 7. Ingesting sources

Ingesting turns raw material (notes, an email, a document, a chat export) into proposed entries. It needs `write_inbox` and a model routed to **chat** (**private_chat** for a private space; see [Models](#models)); without one the server answers "not configured".

Ingest runs in the background. Submitting checks the source at once (size, format, secrets, number of parts, a model routed) and queues it; a worker reads queued sources one at a time, oldest first, and the request returns straight away with a **job**. A job is `queued`, `running` (with progress in parts), then `done` (with its report), `failed` (with the reason) or `cancelled`. A queued job can be cancelled; a running one stops after the part it is on and keeps what the parts read so far proposed (to read the rest, ingest the source again with **Extract again**; what was found already is recognised as a duplicate). Jobs survive a restart: one that was running starts again. Finished jobs are kept for 90 days, and each person sees only their own.

In the web UI, open **Ingest**, choose one or more files (each becomes its own job, with its format guessed from the name and changeable) or paste text, and press **Extract**. **Your ingest jobs** below follows them while the page is open; you can leave and come back. From the CLI:

```bash
mnemosyne-cli ingest --space private meeting-notes.txt
mnemosyne-cli ingest --space private --format markdown journal.md
mnemosyne-cli ingest --space private --format chat-json export.json --owner Khachatur --owner Kh
mnemosyne-cli ingest --space private letter.txt --captured-at 2026-11-02T10:00:00Z
cat email.txt | mnemosyne-cli ingest --space private --source-kind email --source-reference "inbox/2026-12-14"
mnemosyne-cli ingest-jobs                     # yours, newest first
mnemosyne-cli ingest-job 3f988cc7a87a601e     # one job, with its report when done
mnemosyne-cli cancel-ingest 3f988cc7a87a601e
```

**When it was written.** Give the time the material was written (web UI **Written at**, `--captured-at`, `captured_at`) when it is not today, so that words like "tomorrow" in it become the right dates.

**Formats.** `text` (default), `markdown`, or `chat-json`: a transcript as `{"messages": [{"speaker": "Anna", "text": "…", "sent_at": "2026-12-01T10:00:00Z"}]}` or a bare array of such messages.

**What happens:**

1. The text is scanned for secrets (refused if found) and normalized.
2. The original is stored once in the raw archive (`raw/`), addressed by its content. Sending the same material again extracts nothing new unless you tick **Extract again** (`--force`).
3. The text is split into parts and each part is sent to the chat model. Each proposed item must quote the source word for word; items whose quote is not found in the text are dropped, so a model cannot invent facts with a fake citation. The comparison ignores case, spacing, quote and dash styles and Markdown marks such as `**bold**` and headings, and the report shows the quote that was not found. When a model repeats an item within a part, it is kept once and the report says so.
4. Attribution is corrected from the quoted speaker: if the speaker is one of the space's owner names (or the names you pass with `--owner`), it is `stated-by-owner`, otherwise `stated-by-other`.
5. Duplicates of existing entries are dropped. With a chat model routed, related entries are offered to a judge, which marks each proposal as a duplicate, a refinement or a contradiction.
6. Each part's new proposals land in the inbox in one commit as soon as the part is read, so they appear while the job runs, and later parts are checked against them for duplicates. The Inbox page says when sources of yours are still being read for the space.

The report lists the proposals added, the items already known, the items dropped and why, and any warnings.

**Private spaces.** The text of a space marked private reaches only the **private_chat** and **private_embed** routes (typically local models), never the ordinary ones. With no **private_embed** model, a private space gets no vectors and search there matches words only.

---

## 8. Searching and reading

Search looks through the titles and text of entries in every space you can search, or the ones you pick. It combines word matching (BM25) with meaning (vectors from the **embed** model, if configured; without one, search matches words only). Results rank lower when an entry is `contested`, `stale` or past its `stale_after` date. Inbox and archived entries are left out unless you ask for them.

```bash
mnemosyne-cli search "who is the photographer" --space private
mnemosyne-cli search tax --type commitment --include-inbox --limit 10
mnemosyne-cli search tax --as-of 2027-06-01       # rank staleness as of a date
```

Reading an entry shows its full text and header, the entries it links to, and the entries that link to it:

```bash
mnemosyne-cli read private people/sam.md
mnemosyne-cli read private index.md
```

---

## 9. Commitments and reminders

### Commitments

A commitment is an entry whose type has due dates (`commitment` on a new server). Its header fields:

| Field | Meaning |
|---|---|
| `due` | `YYYY-MM-DD`; set when you write it or during review |
| `assignee` | A principal id or display name. Only they are reminded. Without it, every member who can read the space and has reminders on is reminded |
| `completed` | The date it was done. Done commitments get no reminders and are hidden from lists unless asked for |

```bash
mnemosyne-cli commitments                       # open ones, soonest due first
mnemosyne-cli commitments --include-completed --space family
mnemosyne-cli complete private commitments/renew-passport.md             # done today
mnemosyne-cli complete private commitments/renew-passport.md --on 2026-12-10
mnemosyne-cli complete private commitments/renew-passport.md --reopen
```

Completing needs `update_commitment` (owners and editors). Inbox and archived commitments cannot be completed.

### Your reminder settings

Each user sets their own reminders under **Settings** in the web UI or with `mnemosyne-cli notify`. Until you save settings, you get no reminders.

| Setting | Meaning | Default |
|---|---|---|
| Send me reminders | On or off | On once you save |
| Deliver through | Channels the admin created, such as `journal` or `phone`. None: reminders are only listed on the Reminders page | none |
| Days before | Tick the days before the due date to be reminded (up to 8) | 1 day |
| On the due date | Remind on the day itself | yes |
| Overdue: repeat every | After the due date, remind again every N days; `0` reminds once | 7 |
| Overdue: stop after | Stop overdue reminders N days after the due date | 90 |
| Time of day | Local time, `HH:MM` | 09:00 |
| Time zone | Picked from the list of time zones | UTC (the web UI suggests your browser's) |
| Only these spaces | Limit reminders to some spaces; none ticked means every space you can read | all |

```bash
mnemosyne-cli notify show
mnemosyne-cli notify set --enable --channel journal --lead-days 7,1 --at 09:00 --timezone Asia/Yerevan
mnemosyne-cli notify set --overdue-every 3 --overdue-horizon 30 --space private
mnemosyne-cli notify set --all-spaces --no-channels
mnemosyne-cli notify set --disable
```

### How reminders are sent

Every reminder, whatever it comes from, goes through the same log and the same channels, and can be snoozed or marked done. They come from three places:

| Source | Example | Who is reminded |
|---|---|---|
| A commitment's due date | "Renew passport", due 2027-02-01 | The assignee, or every reader of the space with reminders on |
| An entry's schedule | A routine "Water the plants" with `remind: 0 9 * * SAT` | The assignee, or every reader of the space with reminders on |
| A reminder you set | "Check the oven" in 10 minutes; "Stand-up" every weekday at 9:45 | You (an agent working for you may set them for you) |

The scheduler wakes at the next moment something is due, and at least every few minutes (the admin sets the interval), so a reminder set for 14:30 arrives at 14:30. For each open commitment it works out the reminder due now: one of the lead days, the due date, or an overdue repeat, each opening at your delivery time in your time zone. A schedule fires at its times in your time zone. Each reminder is recorded once and sent to each of your channels. If the server was down, you get one catch-up reminder for the latest slot or firing, not a backlog; a set reminder more than the give-up age late is listed but not pushed. Changing a due date starts a new series.

Reminders about an entry reach only people who can still read its space: removing someone from a space, or revoking their token's access, stops them at the next tick.

A failed delivery is retried on later ticks up to the admin's attempt limit; a reminder older than the give-up age is abandoned. Sent reminders are kept for 90 days.

**Message text** looks like `Due in 3 days (2027-02-01): Renew passport [private/commitments/renew-passport.md]`, `Scheduled: Water the plants [home/routines/water-the-plants.md]` or `Reminder: Check the oven`.

### Setting reminders

In the web UI, **Reminders → Set a reminder**: a message, and when:

- **After a wait:** `10m`, `1h30m`, `2d`, `1w`, or a quick button (10 min to 1 day).
- **At a time:** a date and time in your browser's time zone.
- **Repeating:** every day, every weekday, every week on a day, every month on a day, at a time; or a cron line (`minute hour day-of-month month day-of-week`, such as `45 9 * * MON-FRI`).

Optionally it is about an entry (**About an entry**), which then appears as a link. **Coming up** lists what you set and the schedules of routines you read, soonest first, with **Cancel** for those you set. **Sent** lists what was sent, with **Snooze 10 min** (it comes back, as a new reminder) and **Done** (no more delivery attempts).

```bash
mnemosyne-cli remind "Check the oven" --in 10m
mnemosyne-cli remind "Call Anna" --at 2026-12-16T18:30
mnemosyne-cli remind "Stand-up" --cron "45 9 * * MON-FRI" --timezone Asia/Yerevan
mnemosyne-cli remind "Read this again" --in 3d --link home/decisions/use-turso
mnemosyne-cli upcoming
mnemosyne-cli cancel-reminder 1f3a9c2e7b6d4a10
mnemosyne-cli reminders                      # sent, with their ids
mnemosyne-cli snooze 9a8b7c6d5e4f3a2b --in 30m
mnemosyne-cli done 9a8b7c6d5e4f3a2b
```

Times without an offset are read in the time zone you give, or else your own (from your reminder settings). A reminder is at least a minute and at most a year away; at most 500 may wait at once. Set reminders go to the channels you name, or else your reminder channels, even when commitment reminders are switched off in your settings.

**Routines.** An entry of a type with **Schedules** (`routine` on a new server) may carry a schedule: in **Remember**, tick **Remind on a schedule**, choose the repeat, and optionally an end date. Over the API this is `remind` (a cron line) and `remind_until` (a date). The schedule is read in each reader's time zone, so `0 9 * * SAT` means Saturday 9:00 wherever each of them is.

**Agents.** An admin can set an agent to work for one user (**Admin → People**, *Works for*). Its token may then carry `manage_notifications`, and the agent may set, list, cancel, snooze and finish that user's reminders, over MCP `set_reminder` and the other reminder tools. It never sees or changes the user's reminder settings.

### Telegram bot

`mnemosyne-telegram` runs as its own process against `mnemosyne-server`'s REST API and listens locally for reminder pushes from an ordinary `webhook` channel:

```bash
mnemosyne-telegram \
  --url http://127.0.0.1:8080 \
  --listen 127.0.0.1:8082 \
  --bot-token-file /path/to/bot-token \
  --push-secret-file /path/to/push-secret \
  --state-file /var/lib/mnemosyne-telegram/state.json
```

To receive reminders in Telegram, an admin adds a `webhook` channel pointing at `http://127.0.0.1:8082/reminders` with the push secret as its `bearer_token`, and you enable that channel in **Settings → Reminders**.

To link your Telegram account, generate a one-time link code (valid 15 minutes) in **Settings → Chat bot**, with `mnemosyne-cli link`, or via MCP `link_chat`, then send `/link CODE` to the bot in a private chat. Free text is ingested into your chosen space (`/space NAME`), `/inbox` lists proposals with **Accept** / **Reject** buttons, `/tasks` lists open commitments with **Done** buttons, `/search WORDS` searches, and `/unlink` revokes the chat's token.

---

## 10. Connecting AI agents (MCP)

AI clients such as Claude Code use the service over MCP (Streamable HTTP) at `/mcp`. Give each agent its own principal and token, so its actions are attributed and can be revoked.

**1. Create the agent (admin).** In the web UI: **Admin → People**, add `claude` of kind **Agent**; **Spaces**, add it as a member with role **agent-only**; **Tokens**, issue a token for it with the **AI agent** preset. Or with the CLI:

```bash
mnemosyne-cli admin apply '{"action": "put_principal", "principal_id": "claude", "display_name": "Claude Code", "kind": "agent"}'
mnemosyne-cli admin apply '{"action": "set_membership", "space_id": "private", "principal_id": "claude", "role": "agent-only"}'
mnemosyne-cli admin apply '{"action": "issue_token", "principal_id": "claude", "token_id": "claude-code", "all_spaces": true, "operations": ["search", "read", "list_commitments", "write_inbox"]}'
```

Copy the secret from the answer; it is shown once.

**2. Configure the client.** For Claude Code:

```bash
claude mcp add --transport http mnemosyne http://127.0.0.1:7810/mcp \
  --header "Authorization: Bearer mem_..."
```

Other MCP clients take the same URL and header, often as JSON:

```json
{
  "mcpServers": {
    "mnemosyne": {
      "type": "http",
      "url": "http://127.0.0.1:7810/mcp",
      "headers": { "Authorization": "Bearer mem_..." }
    }
  }
}
```

**3. What the agent can do.** The tools:

| Tool | What it does | Needs |
|---|---|---|
| `search` | Search entries | `search` |
| `read` | Read an entry and its links | `read` |
| `remember` | Propose an entry (goes to the inbox, attributed `ai-inferred`) | `write_inbox` |
| `ingest` | Queue a text or transcript for extraction; returns a job at once | `write_inbox`, a chat model (`private_chat` for private spaces) |
| `ingest_jobs`, `ingest_job`, `cancel_ingest_job` | Follow, read and cancel your ingest jobs | `write_inbox` |
| `graph` | Entries and the wikilinks between them | `read` |
| `list_commitments` | List commitments | `list_commitments` |
| `complete_commitment` | Mark a commitment done | `update_commitment` (not in `agent-only`) |
| `review_inbox` | List or review the inbox; `draft_merge` has the chat model write a merged text | `review_inbox` (not in `agent-only`) |
| `whoami` | Who the token belongs to, its spaces, roles and operations | any valid token |
| `reminder_settings` | Show your reminder settings (no arguments) or change them (any field) | `manage_notifications`, users only |
| `list_reminders` | Reminders sent to you, and their delivery | `manage_notifications` (users, or an agent working for one) |
| `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `snooze_reminder`, `reminder_done` | Set reminders, what is coming, snooze and done | `manage_notifications` (users, or an agent working for one) |
| `admin_overview`, `administer`, `provider_models`, `admin_history`, `audit_log` | Administration | admin users only; never agents |

With the `agent-only` role an agent can read and propose, but never accept its own proposals: a person reviews everything it writes.

---

## 11. Administration

Admins configure the server while it runs. Every surface does the same things:

- **Web UI:** **Admin**, one tab per area.
- **CLI:** `mnemosyne-cli admin show`, `mnemosyne-cli admin apply '<json>'`, `mnemosyne-cli admin models <provider>`, `mnemosyne-cli admin history`, `mnemosyne-cli admin audit`.
- **REST:** `GET /v1/admin`, `POST /v1/admin/actions`, `GET /v1/admin/providers/{provider}/models`, `GET /v1/admin/history`, `GET /v1/admin/audit`.
- **MCP:** `admin_overview`, `administer`, `provider_models`, `admin_history`, `audit_log`.

Forms show only what fits: an adapter's own fields, the providers that can serve a task, the roles a person may hold; actions that would be refused (removing the last admin, the only owner of a space, a role in use, the token you are signed in with) are disabled with the reason. The server refuses them anyway.

Each change is one **action**, such as `{"action": "put_space", "space_id": "family"}`. The server checks it, builds what it describes (opens the repository, connects the model, sets up the channel), and only then stores it as a new **configuration revision** and puts it in force. A change that cannot work is refused with a reason and nothing is stored. Changes apply immediately, with no restart; requests already running finish with the old configuration.

Access changes (people, memberships, tokens) take effect at once and are recorded in the audit log; configuration changes (spaces, models, channels, schedule, ingest, git identity) are also numbered revisions with who made them and why.

### Spaces

- **Add a space:** id (lowercase letters, digits, dashes), optional repository path (absolute, or relative to the state directory; default `spaces/<id>`; an existing repository at the path is adopted), owner (default: you), owner names, private.
- **Settings:** private flag and owner names. If you moved a repository, `put_space` with the new `path` points the space there and keeps its members; the path must hold a git repository. Paths inside the state directory are stored relative to it, so moving the whole state directory needs nothing; a space whose repository is gone but found at `spaces/<id>` is pointed there at startup.
- **Members:** add a person with a role, change a role, remove a member.
- **Remove space:** ends all memberships. The repository stays on disk; adding a space with the same id and path later brings it back (with no members).

The service can write only under `/var/lib/mnemosyne`. To keep a repository elsewhere, add the directory to `services.mnemosyne.extraWritablePaths` in the NixOS configuration first.

```bash
mnemosyne-cli admin apply '{"action": "put_space", "space_id": "family", "owner_names": ["Khachatur"]}'
mnemosyne-cli admin apply '{"action": "put_space", "space_id": "vault", "private": true}'
mnemosyne-cli admin apply '{"action": "set_membership", "space_id": "family", "principal_id": "anna", "role": "editor"}'
mnemosyne-cli admin apply '{"action": "remove_membership", "space_id": "family", "principal_id": "anna"}'
mnemosyne-cli admin apply '{"action": "remove_space", "space_id": "family"}'
```

### Planning spaces

A space is three things at once: an **access boundary** (memberships and tokens are per space), a **git repository** (its own history and backups), and a **privacy setting** (the text of `private` spaces reaches only the `private_*` model routes). Decide spaces by those three, never by topic.

- **Split by audience.** Make a space for each group of people who should see the same things: `private` for you alone, `family` for the household, one per team or client whose members differ. If the same people would read both, it is one space.
- **Split by sensitivity.** Health, money, legal papers or anything you would not send to a hosted model go in a space marked private (such as `vault`), with **private_chat** and **private_embed** routed to local models.
- **Do not split by topic.** Topics belong to entry types, folders, titles and `[[wikilinks]]`. Search already spans all your spaces, and links can cross spaces (`[[family/people/sam]]`), but only readers of both sides see such a link, so a split by topic hides connections from people who read only one side.
- **Start with few spaces.** `private` plus one per real sharing need is enough for most people. Splitting later is easier than merging, because a split can follow a folder or type boundary.
- **Choose ids that last.** Ids appear in tokens, links in chats, reminders and backups. Prefer `family` over `smiths-2026`, and `acme` over `project-phoenix` if the project name may change.
- **Give each space its owner names** (Spaces → Settings), so extraction can tell the owner's statements from other people's in that circle.
- **Keep agents narrow.** Give an AI agent `agent-only` in just the spaces it works in, and a token that names those spaces.

### Restructuring later

Needs change: a family grows, a project ends, a shared space should become two. Each change below keeps links working: the server rewrites every link that leads to what changed, in every space, with one commit per space.

| Change | How |
|---|---|
| Change who sees a space | Memberships and roles (Spaces → Members); takes effect at once |
| Move entries to another space (split, or merge two spaces) | Restructure → **Move entries**: choose entries (filter by folder or title, choose all shown) and the target space (`move_entries`). They keep their paths; links to them follow; links inside them that meant their old space now name it; their recorded reminders follow, so nothing is sent twice |
| Rename a space | Restructure → **Rename space** (`rename_space`). Links in every space, the folder (when it is the default `spaces/<id>`), memberships, tokens limited to the space, reminder settings and recorded reminders all take the new name |
| Retire a space | Remove it (memberships end; the repository stays), or keep it with readers only |
| Rename a type's folder | Change the type (Admin → Entry types); new entries go to the new folder, old ones stay |
| Point a space at a moved repository | `put_space` with the new `path` (or just restart, if it is under `spaces/<id>`) |

To merge `work` into `office`: move all of `work`'s entries (filter nothing, **Choose all shown**, page by page if there are many), then remove `work`. To split a folder out: filter by the folder, choose all shown, move.

What does not follow: anything outside the server. Browser bookmarks, links in chat messages, scripts, agent prompts and MCP settings that name the old space or path; the Telegram bot's default space for a chat (choose it again with `/space`); old git commits, which keep the old links as history; and the audit log, which records what happened under the names of the time. Moved entries start a new history in the target repository; their earlier history stays in the source one, whose commit says where they went.

**Signs a space should split:** you keep wishing to share part of it with someone, or an agent needs only one corner of it. **Signs two should merge:** the same people read both, and you keep wanting to link across them.

### Obsidian

Entries are plain Markdown with front matter, so Obsidian can open them. Open the folder that holds all space repositories (`/var/lib/mnemosyne/spaces/`, readable by the `mnemosyne` group) as one vault: full links such as `[[family/people/sam]]` then resolve in Obsidian too. Read only: the server is the only writer, and edits made beside it would conflict with its commits.

### People

Add users and agents, rename them, make users admins. Ids are lowercase and appear in git history and the audit log, so pick them once. Removing a principal ends their memberships and revokes their tokens. Guard rails: only users can be admins, the last admin cannot be demoted or removed, and you cannot remove yourself.

```bash
mnemosyne-cli admin apply '{"action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user"}'
mnemosyne-cli admin apply '{"action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user", "admin": true}'
mnemosyne-cli admin apply '{"action": "remove_principal", "principal_id": "anna"}'
```

### Tokens

A token is for one principal. Choose:

- **Spaces:** specific spaces, or **all spaces** the principal is a member of, including ones added later.
- **Operations:** what the token may do. Presets in the web UI: **Person** (everything but administering), **AI agent** (search, read, list commitments, propose), **Read only**, **Everything** (for admins).

The secret is shown once, when issued. The server stores only its hash, so a lost secret cannot be recovered: revoke the token and issue a new one. Token ids must be unique among active tokens. You cannot revoke the token you are signed in with.

```bash
mnemosyne-cli admin apply '{"action": "issue_token", "principal_id": "anna", "token_id": "anna-phone", "all_spaces": true, "operations": ["search", "read", "list_commitments", "write_inbox", "review_inbox", "update_commitment", "manage_notifications"]}'
mnemosyne-cli admin apply '{"action": "revoke_token", "token_id": "anna-phone"}'
```

### Roles

A role is what a person may do inside a space: a name, a description and a set of space operations. `owner` is built in, grants every space operation and cannot change. The server starts with three more you may change or remove:

| Role | Grants |
|---|---|
| `editor` | search, read, list commitments, propose, review the inbox, complete commitments |
| `reader` | search, read, list commitments |
| `agent-only` | search, read, list commitments, propose (never review) |

Add your own in **Admin → Roles**: for example a `reviewer` who may read and review but not write. A role in use cannot be removed; reassign its holders first. Personal settings and administration are granted on tokens, never on roles.

```bash
mnemosyne-cli admin apply '{"action": "put_role", "name": "reviewer", "description": "Reads and reviews proposals", "operations": ["search", "read", "review_inbox"]}'
mnemosyne-cli admin apply '{"action": "remove_role", "name": "reviewer"}'
```

### Entry types

Entry types are data. A new server starts with nine (below); change, remove or add types in **Admin → Entry types**. A type has:

- **Name** (fixed once created) and **folder** (where accepted entries go; not `inbox` or `archive`).
- **Description:** shown to people, and given to the model when it extracts entries, so it decides what the model files under the type.
- **Due dates:** its entries can have a due date and an assignee, be completed, and get reminders; they are the ones listed under **Commitments**. Without it, `due` and `assignee` are refused.
- **Extractable** (default on): extraction from sources may propose it, and gives a due date only to types with due dates.
- **Schedules:** its entries may carry a repeating reminder (`remind`, a cron line, and optionally `remind_until`), which reminds the assignee, or every reader of the space, each time it fires. See [Setting reminders](#setting-reminders).

The starting types: `commitment` (due dates), `decision`, `person`, `preference`, `project`, `event`, `reference`, `concept`, `sensitive` (not extractable), and `routine` (schedules).

Removing a type keeps existing entries as they are, but new entries cannot use it, and if it had due dates its entries are no longer listed or reminded. The last type cannot be removed. With no extractable type, ingest is unavailable.

```bash
mnemosyne-cli admin apply '{"action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework with a date", "due_dates": true}'
mnemosyne-cli admin apply '{"action": "put_entry_type", "name": "howto", "folder": "howtos", "description": "Step-by-step instructions for recurring tasks"}'
mnemosyne-cli admin apply '{"action": "remove_entry_type", "name": "concept"}'
```

### Models

The service uses models through four **routes**: two kinds of work (reading text with a chat model, turning text into vectors with an embedding model), each for ordinary spaces and for spaces marked private. Each route is set to the **provider** and **model** that serve it; a route with no model is unavailable, and routes never borrow each other's models.

| Route | Used for | Without it |
|---|---|---|
| `chat` | Text from ordinary spaces: extracting entries from ingested sources, and judging whether a new entry (written or ingested) refines or contradicts existing ones, and drafting merged text on request | Ingest is unavailable; new entries are not checked for contradictions (exact duplicates are still caught) |
| `private_chat` | The same work for private spaces | Ingest into private spaces is unavailable |
| `embed` | Vectors for ordinary spaces: search by meaning, near-duplicate detection | Search there matches words only; only exact duplicates are caught |
| `private_embed` | Vectors for private spaces | The same, for private spaces |

A chat route takes an ordered list: the first model is tried, and when it fails (down, an error status, a refusal, an answer cut short or malformed) the next one answers, and so on; the server log says when it falls back, and extracted entries record the model that actually answered. An embedding route takes exactly one model, because vectors from different models cannot be compared.

Extraction asks a lot of a model: strict JSON and exact quotes from the source. Small local models (around 1–3B parameters) mostly paraphrase their quotes, so their items are dropped; use a 7B model or larger, or a hosted one. Local servers often default to a short context (2,048–4,096 tokens) and silently cut longer input: a part is up to 12,000 characters, so give the model at least 8,192 tokens (`num_ctx` in Ollama, `-c` in llama.cpp).

A provider is reached through an **adapter**. The service itself knows only generic ideas (chat, embeddings, answer length, reasoning effort, vector size); each adapter translates them for one kind of provider and describes what it takes, and the admin forms are built from that description. This build has two adapters:

| Adapter | Serves | Takes |
|---|---|---|
| `openai-compatible` | chat and embeddings | A base URL including the API prefix (required), an optional API key. Works with hosted APIs and local servers such as Ollama (`http://127.0.0.1:11434/v1`), vLLM and llama.cpp |
| `anthropic` | chat | An API key (required), an optional base URL, and its own option `server_fallbacks` |

Settings an adapter does not take are refused, whichever adapter it is. A networked adapter also takes `timeout_seconds`, how long to wait for an answer (default 120), or `no_timeout: true` to wait as long as the model needs, for models on slow hardware (**Wait as long as the model needs** in the web UI); connecting gives up after 30 s either way, so a server that is down is still reported at once. It also takes `max_retries` (default 2, at most 10): connection errors, 408, 429 and 5xx are retried, but a timed-out request is not, since the server is still working on it and a retry would only add to its load.

The model is picked from a list the server asks the provider for (its `/models` listing, with the stored key); for the `embed` task, names with "embed" come first. A provider that cannot be reached, or a model it does not list, can still be typed under **Other…**. From the CLI, `mnemosyne-cli admin models local` prints the same list.

A route names a provider and a model, and may set options the provider's adapter supports: `max_output_tokens` and `reasoning_effort` (`low`, `medium`, `high`, `max`) for chat tasks, `dimensions` for embeddings. Options an adapter does not support, or a task it cannot serve, are refused; in the web UI only fitting providers and options are offered.

API keys entered in the UI or API are stored encrypted (see [Secrets](#secrets)) and never shown again; the overview only says that a key is stored. To replace one, type the new key; to remove it, tick **Remove the stored key**.

Examples:

```bash
# A local server for everything, including private spaces
mnemosyne-cli admin apply '{"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1"}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "chat", "routes": [{"provider": "local", "model": "qwen2.5:14b"}]}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "private_chat", "routes": [{"provider": "local", "model": "qwen2.5:14b"}]}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "embed", "routes": [{"provider": "local", "model": "nomic-embed-text"}]}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "private_embed", "routes": [{"provider": "local", "model": "nomic-embed-text"}]}'

# A hosted model first, the local one when it fails
mnemosyne-cli admin apply '{"action": "route_task", "task": "chat", "routes": [{"provider": "cloud", "model": "claude-opus-5-5"}, {"provider": "local", "model": "qwen2.5:14b"}]}'

# A hosted chat model for extraction and conflict checks
mnemosyne-cli admin apply '{"action": "put_model_provider", "name": "cloud", "adapter": "anthropic", "api_key": {"set": "..."}}'
mnemosyne-cli admin apply '{"action": "route_task", "task": "chat", "routes": [{"provider": "cloud", "model": "claude-opus-5-5", "reasoning_effort": "medium"}]}'

# Unroute a route, remove a provider
mnemosyne-cli admin apply '{"action": "route_task", "task": "private_embed", "routes": []}'
mnemosyne-cli admin apply '{"action": "remove_model_provider", "name": "local"}'
```

Changing **embed** re-indexes the ordinary spaces with the new model, and changing **private_embed** the private ones, since old and new vectors cannot be compared; so does marking a space private or ordinary. Routes saved under the earlier task names are read as the new ones: `extract` as `chat` (or `conflict_check`, if only that was set), `sensitive` as `private_chat`; `summarize` was never used and is dropped. Earlier versions had a built-in `hashing` embedder; a server updated from one drops that provider and its route on start, so search matches words until you route `embed` to a real model. A provider cannot be removed while a route uses it.

<a id="reminders-1"></a>
### Reminders

**Schedule:** how often the scheduler ticks (default 300 seconds), how many delivery attempts a reminder gets per channel (5), and after how many hours an undelivered reminder is abandoned (24). A new interval applies at once.

**Channels** are what users choose from in their reminder settings:

- `log`: writes `reminder for <user>: <message>` to the server log (`journalctl -u mnemosyne`).
- `webhook`: POSTs JSON to a URL, with an optional bearer token sent as `Authorization: Bearer …` (stored encrypted). The body is `{"event": {…}, "message": "Due today (2027-03-10): …"}`, where `event` holds the user, space, entry path, title, due date, kind (`upcoming`, `due_today`, `overdue`) and the days until or past the due date. Any 2xx answer counts as delivered. Point it at something that accepts JSON: a Home Assistant webhook automation, an n8n flow, or a small script that forwards `message` to your phone.

```bash
mnemosyne-cli admin apply '{"action": "put_channel", "name": "journal", "kind": "log"}'
mnemosyne-cli admin apply '{"action": "put_channel", "name": "phone", "kind": "webhook", "url": "https://hooks.example.org/mnemosyne", "bearer_token": {"set": "..."}}'
mnemosyne-cli admin apply '{"action": "set_reminder_schedule", "tick_seconds": 60, "max_attempts": 5, "max_delivery_age_hours": 24}'
mnemosyne-cli admin apply '{"action": "remove_channel", "name": "phone"}'
```

Removing a channel abandons pending deliveries to it; users who chose it keep the name in their settings until they change them.

### General

- **Git identity:** the name and email on commits the service makes in space repositories. The person who made each change is named in the commit message.
- **Ingestion:** characters per model call, most calls per source, largest source in bytes, the similarity at which an entry counts as a duplicate or goes to the conflict judge, how many existing entries the judge sees, and the confidence below which extracted items are dropped.

```bash
mnemosyne-cli admin apply '{"action": "set_committer", "name": "Mnemosyne on rogstrix", "email": "mnemosyne@rogstrix"}'
mnemosyne-cli admin apply '{"action": "set_ingest_settings", "settings": {"max_part_chars": 12000, "max_parts": 40, "max_source_bytes": 2000000, "duplicate_similarity": 0.95, "related_similarity": 0.75, "max_neighbors": 4, "min_confidence": 0.5}}'
```

`set_ingest_settings` replaces all the values (the example shows the defaults); start from `settings.ingest` in `mnemosyne-cli --json admin show`.

### History and audit

**Admin → History** (or `mnemosyne-cli admin history`) lists configuration revisions, newest first, with who made each and a summary. The **audit log** (`mnemosyne-cli admin audit`, `--denied` for refusals only) records every access decision: who, which operation, which space and entry, allowed or denied, and why. It is the place to look when someone says they cannot do something.

### Secrets

API keys and webhook tokens entered through the admin API are encrypted (AES-256-GCM) with the key in `/var/lib/mnemosyne/master.key` and stored in `config.turso`. They are never returned by any API. Keep `master.key` with your backups: without it, stored secrets cannot be read and must be entered again (everything else still works).

### Two admins at once

If two admins change the configuration at the same moment, the second change is checked against the revision it started from and refused with a conflict (HTTP 409) instead of overwriting the first. Reload and try again.

---

## 12. Access control in detail

A request is allowed when **both** of these hold:

1. **The token** includes the operation and covers the space (named in it, or "all spaces").
2. **The principal's role** in that space allows the operation.

Roles are data an admin defines (see [Roles](#roles)); the table shows the defaults the server starts with.

| Operation | `owner` (built in) | `editor` | `reader` | `agent-only` |
|---|:-:|:-:|:-:|:-:|
| `search` | ✓ | ✓ | ✓ | ✓ |
| `read` | ✓ | ✓ | ✓ | ✓ |
| `list_commitments` | ✓ | ✓ | ✓ | ✓ |
| `write_inbox` (remember, ingest) | ✓ | ✓ | | ✓ |
| `review_inbox` | ✓ | ✓ | | |
| `update_commitment` | ✓ | ✓ | | |
| `manage_space` | ✓ | | | |

Two operations are not tied to a space and are checked against the token and the principal instead:

- `manage_notifications`: a user's own reminder settings and reminders. Users only.
- `administer`: the admin API. Users marked admin only.

A token is issued only with operations its holder can use: an agent's token cannot carry `manage_notifications` or `administer`, and only an admin's can carry `administer`.

Every decision, allowed or denied, is written to the audit log.

---

## 13. Running the service

### Where things are

Everything lives in the state directory, `/var/lib/mnemosyne` on the NixOS host:

| Path | Contents | Back up? |
|---|---|---|
| `spaces/<id>/` | The git repository of each space | Yes |
| `config.turso` | Configuration revisions and encrypted secrets | Yes |
| `master.key` | Key for the stored secrets | Yes, keep it private |
| `policy.turso` | People, memberships, token hashes, audit log | Yes |
| `notify.turso` | Reminder settings and the reminder log | Yes |
| `jobs.turso` | The ingest queue: sources waiting to be read, and finished jobs for 90 days | Yes, to keep queued work |
| `raw/` | Archived originals of ingested sources | Yes |
| `admin.token` | The first admin's token | Optional |
| `index.turso` | Search index | No: rebuilt from the repositories |

### Backups

Stop the service so the databases are consistent, copy the directory, start it again:

```bash
sudo systemctl stop mnemosyne
sudo tar -C /var/lib -czf mnemosyne-$(date +%F).tar.gz mnemosyne
sudo systemctl start mnemosyne
```

To restore, stop the service, put the directory back (owned by `mnemosyne:mnemosyne`), and start it. If `index.turso` is missing or out of date, it is rebuilt at start.

The space repositories are ordinary git repositories, so you can also clone or push them elsewhere as a copy. Do not edit them by hand while the service runs: the service is their only writer, and edits behind its back skip validation and review.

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

### Lost admin access

If no admin token is left (lost, revoked or the admin removed):

```bash
sudo systemctl stop mnemosyne
sudo -u mnemosyne mnemosyne-server --state-dir /var/lib/mnemosyne reset-admin-token
sudo systemctl start mnemosyne
cat /var/lib/mnemosyne/admin.token
```

This issues a new `admin` token for an existing admin user, or recreates the `admin` user if none is left.

---

## 14. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "That token was not accepted" / HTTP 401 | Wrong, revoked or deleted token, or its owner was removed. Check with `mnemosyne-cli whoami`; issue a new token |
| HTTP 403 / "Not allowed" | The token lacks the operation, does not cover the space, or the role does not allow it. The message names the reason (`operation_not_in_token_scope`, `space_not_in_token_scope`, `no_space_membership`, `insufficient_role`, `not_a_user`, `not_an_admin`). `mnemosyne-cli admin audit --denied` shows recent refusals |
| A menu item is missing in the web UI | The token or role does not allow it. **Settings** shows your spaces and permitted operations |
| "Not available on this server: no model is routed for task `chat`" | Route it in **Admin → Models** |
| An admin change is refused with "bad request" | It could not be put to use; the message says why (a provider without its key, a task routed to a provider that cannot serve it, a webhook without a URL, a path inside the service's state) |
| HTTP 409 on an admin change | Someone else changed the configuration meanwhile; reload and retry. Or a guard rail: last admin, removing yourself, revoking your own token, reusing an active token id |
| A red banner in **Admin**: "could not use part of its configuration at startup" | Something stored no longer works (a repository path gone, a provider key environment variable missing). The server started without it; fix it from **Admin** |
| No reminders | Check, in order: the commitment is `active`, not done, and has a `due` date; you can read its space and the `assignee` (if any) is you; your **Settings** have reminders on, a channel chosen, and the right time zone and time of day; the admin created that channel; **Reminders** shows the reminder and its delivery state; `journalctl -u mnemosyne` for errors |
| Search misses obvious matches by meaning | No **embed** route: search matches words only. Route `embed` to an embedding model, such as `nomic-embed-text` on a local Ollama |
| "contains what looks like a … key; remove it" when writing or ingesting | The text contains an API key or private key. Remove it; the service will not commit secrets |
| Ingest says "already ingested" | That exact text was ingested before. Tick **Extract again** / `--force` to extract anyway |
| The web UI says it cannot reach the server | `systemctl status mnemosyne`; the web UI forwards to the URL in `services.mnemosyne.web.upstream` |

---

## 15. Reference

### REST API

All endpoints except `/healthz` need `Authorization: Bearer <token>`. Every list (search hits, inbox items, commitments, reminders, configuration history, audit events) comes in pages: send `limit` (1 to 500; each list has its own default) and `offset` (from 0, at most 10 000), and the answer carries `page: {offset, limit, next_offset}`, where `next_offset` is absent on the last page. Errors are `{"code": "...", "error": "..."}` with HTTP 400 (including a body that does not fit the request: an unknown field, a field that does not belong with the others, a value out of range; the message names it), 401, 403, 404, 409, 503 (not configured) or 502 (model provider failed).

| Method | Path | Body or query | Purpose |
|---|---|---|---|
| `GET` | `/healthz` | | Liveness |
| `GET` | `/v1/session` | | The caller: principal, token, spaces with role and operations, `admin` |
| `POST` | `/v1/search` | `query`, `spaces`, `entry_types`, `include_inbox`, `include_archived`, `as_of_date`, `limit` | Search |
| `GET` | `/v1/spaces/{space}/entries/{path}` | | Read an entry and its links |
| `GET` | `/v1/spaces/{space}/inbox` | | List the inbox |
| `POST` | `/v1/spaces/{space}/inbox` | `entry_type`, `title`, `body`, `attribution`, `sources`, `target_path`, `stale_after`, `due`, `assignee`, `extra` | Propose an entry (201, or 200 with `outcome: duplicate`) |
| `POST` | `/v1/spaces/{space}/inbox/review` | `inbox_path`, `decision`, and only what that decision takes: `accept`/`edit`: `destination_path`, `title`, `body`, `entry_type`, `stale_after` (an edit changes at least one); `merge`: `merge_into`, `body`; `reject`: nothing | Review a proposal |
| `POST` | `/v1/spaces/{space}/inbox/merge-draft` | `inbox_path`, `merge_into` | The chat model's draft of the merged `body` (and `drafted_by`); changes nothing. Needs `review_inbox` |
| `POST` | `/v1/spaces/{space}/ingest` | `source_kind`, `source_reference`, `format`, `content`, `captured_at`, `owner_names`, `force` | Queue a source; answers 202 with the job |
| `GET` | `/v1/ingest/jobs` | `space?`, `limit`, `offset` | Your ingest jobs, newest first |
| `GET` | `/v1/ingest/jobs/{job_id}` | | One job: state, progress, report or error |
| `DELETE` | `/v1/ingest/jobs/{job_id}` | | Cancel a queued job, or stop a running one after its part |
| `GET` | `/v1/graph` | `spaces` (comma-separated), `include_inbox`, `include_archived` | The knowledge graph: `nodes` (`id` is `space:path`; `missing` for links to nothing), `edges` (`kind`: `link`, or `merged_into` from an archived proposal to the entry it was merged into), `truncated` past 5000 nodes |
| `GET` | `/v1/commitments` | `spaces` (comma-separated), `include_inbox`, `include_archived`, `include_completed`, `limit` | List commitments |
| `GET` | `/v1/spaces/{space}/commitments` | as above | List one space's commitments |
| `POST` | `/v1/spaces/{space}/commitments/complete` | `path`, and `completed_on` or `reopen: true` (not both) | Complete or reopen |
| `GET` | `/v1/notifications/preferences` | | Your reminder settings and the available channels |
| `PUT` | `/v1/notifications/preferences` | any of `enabled`, `channels`, `lead_days`, `remind_on_due_date`, `overdue_repeat_days`, `overdue_horizon_days`, `deliver_at`, `timezone`, `spaces` | Change them |
| `GET` | `/v1/reminders` | `limit`, `offset` | Reminders sent to you, with delivery states and `event_id` |
| `POST` | `/v1/reminders` | `message`, one of `in` / `at` / `cron`, `timezone?`, `link?`, `channels?` | Set a reminder (201) |
| `GET` | `/v1/reminders/upcoming` | `limit`, `offset` | Set reminders and schedules to come |
| `DELETE` | `/v1/reminders/upcoming/{reminder_id}` | | Cancel a set reminder |
| `POST` | `/v1/reminders/{event_id}/snooze` | `in?` (default `10m`) | Bring a sent reminder back later |
| `POST` | `/v1/reminders/{event_id}/done` | | Mark a sent reminder done |
| `POST` | `/v1/notifications/link-codes` | | Make a one-time 15-minute chat link code (users only) |
| `DELETE` | `/v1/notifications/link` | | Revoke the calling chat-link token |
| `POST` | `/v1/link-codes/redeem` | `code`, `label?` | Exchange a link code for a scoped user token (no auth; rate-limited) |
| `GET` | `/v1/admin` | | Admins: configuration, people, memberships, tokens, stored secret names, problems |
| `POST` | `/v1/admin/actions` | one action (below) | Admins: make a change |
| `GET` | `/v1/admin/providers/{provider}/models` | | Admins: the models the provider offers, asked of it with its stored key |
| `GET` | `/v1/admin/history` | `limit` | Admins: configuration revisions |
| `GET` | `/v1/admin/audit` | `limit`, `space`, `outcome` (`allowed`, `denied`) | Admins: audit log |

### Admin actions

Fields marked `?` are optional. Secrets are sent as `{"set": "value"}` to set or replace, or `"clear"` to remove; leave the field out to keep what is stored.

| Action | Fields |
|---|---|
| `put_space` | `space_id`, `path?` (only when adding), `private?`, `owner_names?`, `owner?` (only when adding; default: you) |
| `remove_space` | `space_id` |
| `put_principal` | `principal_id`, `display_name`, `kind` (`user`, `agent`), `admin?` (users only), `acts_for?` (agents only: the user it works for) |
| `remove_principal` | `principal_id` |
| `set_membership` | `space_id`, `principal_id`, `role` (an existing role; agents cannot be `owner`) |
| `remove_membership` | `space_id`, `principal_id` |
| `issue_token` | `principal_id`, `operations` (at least one), `spaces` or `all_spaces: true` (one of them), `token_id?`, `description?` |
| `revoke_token` | `token_id` |
| `put_model_provider` | `name`, `adapter`, and what that adapter takes: `base_url?`, `api_key?`, `timeout_seconds?` or `no_timeout?: true`, `max_retries?`, `options?` (`{key: true/false}`) |
| `remove_model_provider` | `name` |
| `route_task` | `task` (`chat`, `private_chat`, `embed`, `private_embed`), `routes`: a list of `{provider, model, max_output_tokens?, reasoning_effort?, dimensions?}` in the order to try them (at most one for `embed`; none to unroute) |
| `put_channel` | `name`, `kind`: `log` (nothing else) or `webhook` with `url`, `timeout_seconds?`, `bearer_token?` |
| `remove_channel` | `name` |
| `set_reminder_schedule` | at least one of `tick_seconds`, `max_attempts`, `max_delivery_age_hours` (each 1 or more) |
| `set_ingest_settings` | `settings`: `{max_part_chars, max_parts, max_source_bytes, duplicate_similarity, related_similarity, max_neighbors, min_confidence}` |
| `set_committer` | `name`, `email` |
| `put_entry_type` | `name`, `folder`, `description`, `due_dates?` (default false), `extractable?` (default true), `schedules?` (default false) |
| `remove_entry_type` | `name` (not the last type) |
| `put_role` | `name`, `description`, `operations` (space operations, at least one; not `owner`) |
| `remove_role` | `name` (when nobody holds it) |
| `move_entries` | `from`, `to`, `paths` (one or more entry paths): move entries, rewriting every link to them; reminders follow |
| `rename_space` | `space_id`, `new_id`: rename a space everywhere (links in all spaces, default folder, memberships, token scopes, reminders, settings) |

Every field is checked when the request is read: names must be lowercase identifiers, URLs absolute `http(s)://`, emails real addresses, numbers in range, and combinations that cannot work (an option the chosen kind does not take, both `spaces` and `all_spaces`, a webhook without a URL) are refused with a 400 that names the field. Nothing is stored.

The answer is `{"summary": "...", "revision": 7}` (the new configuration revision, for configuration changes) and, for `issue_token`, `"issued_token": {"token_id": "...", "secret": "mem_..."}`.

### MCP tools

`search`, `read`, `remember`, `ingest`, `list_commitments`, `complete_commitment`, `review_inbox`, `whoami`, `reminder_settings`, `list_reminders`, `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `snooze_reminder`, `reminder_done`, `link_chat`; for admins `admin_overview`, `provider_models`, `administer` (takes one admin action), `admin_history`, `audit_log`. The endpoint is `POST /mcp` with the bearer token; `tools/list` describes each tool's arguments.

### CLI commands

List commands (`search`, `inbox list`, `commitments`, `reminders`, `admin history`, `admin audit`) take `--limit` and `--offset`; when more follow, they end with `More: add --offset N`. In the web UI every list has **Previous** and **Next** under it.

| Command | Purpose |
|---|---|
| `mnemosyne-cli whoami` | Who you are, your spaces, roles and operations |
| `mnemosyne-cli search <query> [--space S]… [--type T]… [--include-inbox] [--include-archived] [--as-of D] [--limit N]` | Search |
| `mnemosyne-cli read <space> <path>` | Read an entry |
| `mnemosyne-cli remember --space S --type T --title … --body … [--attribution A] [--source X]… [--target-path P] [--stale-after D] [--due D] [--assignee WHO] [--extra KEY=VALUE]…` | Propose an entry |
| `mnemosyne-cli ingest --space S [FILE or -] [--format text\|markdown\|chat-json] [--owner NAME]… [--source-kind K] [--source-reference R] [--captured-at TIME] [--force]` | Queue a source; prints the job id |
| `mnemosyne-cli ingest-jobs [--space S]`, `ingest-job ID`, `cancel-ingest ID` | Follow, read and cancel your ingest jobs |
| `mnemosyne-cli inbox list <space>` | List the inbox |
| `mnemosyne-cli inbox accept <space> <inbox-path> [--destination P] [--title …] [--body …] [--type T] [--stale-after D]` | Accept, optionally with edits |
| `mnemosyne-cli inbox edit <space> <inbox-path> [same options]` | Edit, keep in the inbox |
| `mnemosyne-cli inbox merge <space> <inbox-path> --into P [--body …]` | Merge into an entry |
| `mnemosyne-cli inbox draft-merge <space> <inbox-path> --into P` | Print the chat model's merged text; changes nothing |
| `mnemosyne-cli inbox reject <space> <inbox-path>` | Reject |
| `mnemosyne-cli graph [--space S]… [--include-inbox] [--include-archived]` | The knowledge graph, as `source -> target` lines (`=merged=>` for a merged proposal) (`--json` for all of it) |
| `mnemosyne-cli commitments [--space S]… [--include-completed] [--include-inbox] [--include-archived] [--limit N] [--offset N]` | List commitments |
| `mnemosyne-cli complete <space> <path> [--on D \| --reopen]` | Complete or reopen |
| `mnemosyne-cli reminders [--limit N] [--offset N]` | Reminders sent to you |
| `mnemosyne-cli remind MESSAGE (--in W | --at T | --cron C) [--timezone Z] [--link space/path] [--channel C]…` | Set a reminder |
| `mnemosyne-cli upcoming`, `cancel-reminder ID`, `snooze EVENT [--in W]`, `done EVENT` | What is coming; cancel, snooze, done |
| `mnemosyne-cli notify show` | Your reminder settings |
| `mnemosyne-cli notify set [--enable\|--disable] [--channel C]… [--no-channels] [--lead-days 7,1] [--remind-on-due-date true\|false] [--overdue-every N] [--overdue-horizon N] [--at HH:MM] [--timezone TZ] [--space S]… [--all-spaces]` | Change them |
| `mnemosyne-cli link` | Make a one-time link code for a chat bot |
| `mnemosyne-cli admin show` | Admins: the configuration and access |
| `mnemosyne-cli admin apply '<json>'` (or `-` for stdin) | Admins: one action |
| `mnemosyne-cli admin models PROVIDER` | Admins: the models a provider offers |
| `mnemosyne-cli admin history [--limit N]` | Admins: configuration revisions |
| `mnemosyne-cli admin audit [--limit N] [--denied] [--space S]` | Admins: audit log |

Global options: `--url` (`MNEMOSYNE_URL`), `--token` (`MNEMOSYNE_TOKEN`), `--token-file` (`MNEMOSYNE_TOKEN_FILE`), `--json`.

### Server and web UI

| Program | Options (environment) |
|---|---|
| `mnemosyne-server` | `--state-dir` (`MNEMOSYNE_STATE_DIR`), `--listen` (`MNEMOSYNE_LISTEN`, default `127.0.0.1:8080`); subcommand `reset-admin-token` |
| `mnemosyne-web` | `--listen` (`MNEMOSYNE_WEB_LISTEN`, default `127.0.0.1:8081`), `--upstream` (`MNEMOSYNE_URL`), `--timeout-seconds` (`MNEMOSYNE_WEB_TIMEOUT_SECONDS`, 300), `--max-body-bytes` (`MNEMOSYNE_WEB_MAX_BODY_BYTES`, 8 MiB) |
| `mnemosyne-telegram` | `--url` (`MNEMOSYNE_URL`, `http://127.0.0.1:8080`), `--listen` (`MNEMOSYNE_TELEGRAM_LISTEN`, `127.0.0.1:8082`), `--bot-token-file` (`MNEMOSYNE_TELEGRAM_BOT_TOKEN_FILE`), `--push-secret-file` (`MNEMOSYNE_TELEGRAM_PUSH_SECRET_FILE`), `--state-file` (`MNEMOSYNE_TELEGRAM_STATE_FILE`, `mnemosyne-telegram.json`), `--telegram-api-url` (`MNEMOSYNE_TELEGRAM_API_URL`, `https://api.telegram.org`) |

### NixOS options

| Option | Default | Meaning |
|---|---|---|
| `services.mnemosyne.enable` | `false` | Run the server |
| `services.mnemosyne.listenAddress` | `127.0.0.1:8080` | Server address |
| `services.mnemosyne.extraWritablePaths` | `[]` | Directories outside `/var/lib/mnemosyne` where space repositories may live |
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
| `services.mnemosyne.telegram.botTokenFile` | `null` | File holding the Telegram bot token (required when enabled) |
| `services.mnemosyne.telegram.pushSecretFile` | `null` | File holding the reminder-push bearer secret (required when enabled) |
| `services.mnemosyne.telegram.telegramApiUrl` | `https://api.telegram.org` | Telegram Bot API base URL |
