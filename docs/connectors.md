# Passive Connector Webhook Contract

External tools and background bridges feed Mnemosyne over a single channel-agnostic HTTP contract rather than embedding LLM logic or database code of their own. Every connector sends raw events (and optional binary attachments) to the authenticated owner REST API, where Mnemosyne archives the immutable raw payload in `<state-dir>/raw/`, runs extraction against the live schema catalog (`EntryType`s and active `TableSchema`s), enforces verbatim quote verification and entity disambiguation, and emits an atomic [`ChangeSet`].

---

## 1. Endpoints & Authentication

All connector endpoints require the owner bearer token:

```http
Authorization: Bearer <MNEMOSYNE_OWNER_TOKEN>
```

Base URL defaults to `http://127.0.0.1:4197` (or your reverse-proxied host).

### 1.1 Upload Binary Attachment (Optional)

Use `POST /v1/attachments` when an event carries a receipt image, PDF, scanned warranty, or audio/photo file to link into a table's `attachment` column or note `sources`.

```http
POST /v1/attachments?filename=receipt-2026-12-28.jpg&mime=image/jpeg
Authorization: Bearer <MNEMOSYNE_OWNER_TOKEN>
Content-Type: image/jpeg

<raw binary bytes, max 25 MiB>
```

- Query parameters (`AttachmentParams`, all optional):
  - `filename`: original file name (`Line`).
  - `mime`: explicit MIME type (`Line`). Falls back to the HTTP `Content-Type` header when omitted (unless `application/octet-stream`).
- **Response (`201 Created`)**:

```json
{
  "attachment_ref": "attachment:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
  "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
  "filename": "receipt-2026-12-28.jpg",
  "mime": "image/jpeg",
  "extension": "jpg",
  "byte_length": 48210,
  "created_at": "2026-12-28T10:14:22Z"
}
```

Blobs are content-addressed in `<state-dir>/attachments/<sha256[0..2]>/<sha256>.<ext>` and can be fetched via `GET /v1/attachments/{sha256}`.

---

### 1.2 Transcribe Audio (Optional)

Connectors that receive raw audio without a transcript (such as a wearable recorder or voice memo daemon) can call `POST /v1/transcribe` (adding `&sensitive=true` when the audio should only reach providers with `allow_sensitive: true`) before `POST /v1/capture`:

```http
POST /v1/transcribe?file_name=wearable-20261228.ogg&sensitive=false
Authorization: Bearer <MNEMOSYNE_OWNER_TOKEN>
Content-Type: audio/ogg

<raw audio bytes, max 25 MiB>
```

**Response (`200 OK`)**:

```json
{
  "text": "Reminder to pick up air filters from Hardware Depot tomorrow at five.",
  "model": "whisper-1"
}
```

---

### 1.3 Capture Raw Event

```http
POST /v1/capture
Authorization: Bearer <MNEMOSYNE_OWNER_TOKEN>
Content-Type: application/json
```

#### Request Schema (`CaptureRequest`, `deny_unknown_fields`)

| Field | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `source_kind` | `string` (`Line`) | Yes | Stable channel identifier (e.g. `"bank-sms"`, `"google-calendar"`, `"git-hook"`, `"wearable-voice"`, `"das-iot"`). |
| `source_reference` | `string` (`Line`) | Yes | Unique per-item locator inside that source (e.g. SMS ID, calendar event UID, `<repo>@<sha>`, device reading ID). Recorded in provenance (`<source_kind>:<source_reference>`). |
| `format` | `"text" \| "markdown" \| "chat-json"` | No | Payload normalization hint. Defaults to `"text"`. |
| `content` | `string` (`Text`) | Yes | Raw text/Markdown or `chat-json` payload. Scanned for secrets *before* LLM extraction or DB persistence. |
| `attachment_refs` | `string[]` | No | List of `"attachment:<sha256>"` strings returned by `POST /v1/attachments`. Injected into extraction context so operations can reference them. |
| `captured_at` | RFC 3339 timestamp | No | Event capture timestamp in UTC. Defaults to server `Utc::now()`. Used as anchor for relative dates (`"yesterday"`, `"next Friday"`). |
| `owner_names` | `string[]` | No | Override server `owner_names` for resolving first-person references (`"I"`, `"my"`). |
| `sensitive` | `boolean` | No | When `true`, routes `capture` extraction only to `allow_sensitive: true` providers, marks created entries `sensitive: true`, and skips non-`allow_sensitive` embedders. |

#### Review Policy & `ChangeSet` Lifecycle States

`POST /v1/capture` always returns **`201 Created`** with a [`ChangeSet`] object whose `status` is one of three initial states:

1. **`needs_clarification`**: One or more entity mentions are ambiguous (multiple candidates) or fields need owner input. The `clarifications` array holds structured questions to answer via `POST /v1/changesets/{id}/resolve`.
2. **`pending_review`**: Operations are resolved and ready, waiting for owner confirmation (`POST /v1/changesets/{id}/commit`) or rejection (`POST /v1/changesets/{id}/reject`).
   - **Important for passive connectors:** Only owner-direct interactive sources (`owner`, `direct`, `cli`, `web`, `telegram`, `mcp`, `voice`, `manual`) can auto-apply into `auto_apply` tables. Passive connector `source_kind` values (such as `bank-sms`, `google-calendar`, `git-hook`, `wearable-voice`, `das-iot`) **always** stage in `pending_review` (or `needs_clarification`) so background webhooks never silently mutate your world model without confirmation.
3. **`applied`**: Only reachable for owner-direct `source_kind` values writing strictly to `review_policy: "auto_apply"` tables. Reversible via `POST /v1/changesets/{id}/revert`.

#### Error Codes

- `400 Bad Request`: Empty content, invalid JSON / unknown field (`deny_unknown_fields`), secret detected in `content` (`"capture appears to contain ..."`), payload exceeds `max_source_bytes`, or extractor output failed quote verification.
- `401 Unauthorized`: Missing or invalid bearer token.
- `403 Forbidden`: `sensitive: true` requested, but no candidate on the `capture` route has `allow_sensitive: true`.
- `502` / `503`: Upstream extraction model unavailable or misconfigured (route `capture` in Admin). Connectors should retry `5xx` with bounded exponential backoff and avoid dropping `4xx` payloads without logging them locally.

---

## 2. Example Connector Payloads

### 2.1 Bank SMS Forwarder

An Android/Termux or Tasker forwarder posts an incoming transaction SMS to `POST /v1/capture`:

```json
{
  "source_kind": "bank-sms",
  "source_reference": "sms-msg-20261228-9941",
  "format": "text",
  "content": "ACME Bank: Card ending 4812 charged $148.75 at Spark Electric on 2026-12-28. Auth #882104.",
  "captured_at": "2026-12-28T14:22:05Z"
}
```

**Response (`201 Created`)**:

```json
{
  "id": "chg_01JFZ9R3M2T0X4N8Q1P7K9W5VA",
  "status": "pending_review",
  "source_kind": "bank-sms",
  "source_reference": "sms-msg-20261228-9941",
  "raw_archive_hash": "sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
  "summary": "Spark Electric charge $148.75 on 2026-12-28",
  "operations": [
    {
      "op": "insert_row",
      "table": "expenses",
      "cells": {
        "vendor": "Spark Electric",
        "amount": 148.75,
        "paid_on": "2026-12-28"
      },
      "source": "bank-sms:sms-msg-20261228-9941",
      "quotes": ["Card ending 4812 charged $148.75 at Spark Electric on 2026-12-28"]
    }
  ],
  "clarifications": [],
  "created_operations": [],
  "created_at": "2026-12-28T14:22:06Z",
  "applied_at": null
}
```

---

### 2.2 Google Calendar Sync

A periodic sync timer forwards changed calendar events (e.g. a dentist or 1:1 meeting invite) using `"markdown"` formatting:

```json
{
  "source_kind": "google-calendar",
  "source_reference": "primary/evt_9k3m2p8x1v",
  "format": "markdown",
  "content": "# Calendar Event: Q1 Architecture Review with Aram\n- When: 2027-01-06 10:00 UTC to 10:45 UTC\n- Attendees: Aram Vardanyan (aram@example.com), Self\n- Notes: Confirm PostgreSQL vs Turso retention limits.",
  "captured_at": "2026-12-28T15:00:00Z"
}
```

**Response (`201 Created`)** — if two `"Aram"` people exist without an exact disambiguating match, Mnemosyne pauses for owner selection:

```json
{
  "id": "chg_01JFZ9T8K4Q7M2N9R6P1V3W5XA",
  "status": "needs_clarification",
  "source_kind": "google-calendar",
  "source_reference": "primary/evt_9k3m2p8x1v",
  "raw_archive_hash": "sha256:d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35",
  "summary": "Q1 Architecture Review with Aram on 2027-01-06",
  "operations": [
    {
      "op": "create_note",
      "entry_type": "event",
      "title": "Q1 Architecture Review with Aram",
      "body": "Scheduled 2027-01-06 10:00 UTC with [[Aram]] to confirm retention limits.",
      "links": ["Aram"],
      "sources": ["google-calendar:primary/evt_9k3m2p8x1v"],
      "quotes": ["Q1 Architecture Review with Aram", "2027-01-06 10:00 UTC"]
    }
  ],
  "clarifications": [
    {
      "question_id": "q_01",
      "kind": {
        "kind": "ambiguous_entity",
        "mention": "Aram",
        "candidates": [
          {
            "entry_id": "ent_01JFZ800000000000000000001",
            "label": "Aram Vardanyan",
            "detail": "person • ATG"
          },
          {
            "entry_id": "ent_01JFZ800000000000000000002",
            "label": "Aram Electric",
            "detail": "person • Contractor"
          }
        ]
      },
      "prompt": "Which \"Aram\" does \"Q1 Architecture Review with Aram\" refer to?",
      "affected_op_indices": [0],
      "answer": null
    }
  ],
  "created_operations": [],
  "created_at": "2026-12-28T15:00:01Z",
  "applied_at": null
}
```

The owner resolves `q_01` in the web UI, CLI (`mnemosyne changeset resolve ...`), or Telegram inline buttons, then commits the ChangeSet.

---

### 2.3 Git Commit Hook

A `post-commit` hook summarizes architectural or milestone commits (excluding code diffs/secrets) into Mnemosyne:

```json
{
  "source_kind": "git-hook",
  "source_reference": "memory@a84c2f91e04b7d21",
  "format": "markdown",
  "content": "Commit a84c2f91 in `memory` (branch `main`, author Alice):\n\nfeat(export): add Obsidian OKF bundle and RFC-4180 CSV table export\n\nRewrites [[ent_<ulid>]] links to human titles and appends entity table slices.",
  "captured_at": "2026-12-28T16:10:44Z"
}
```

**Response (`201 Created`)**:

```json
{
  "id": "chg_01JFZ9Z2H8P3N1Q6W4M9K7T2YB",
  "status": "pending_review",
  "source_kind": "git-hook",
  "source_reference": "memory@a84c2f91e04b7d21",
  "raw_archive_hash": "sha256:4e07408562bedb8b60ce05c1decfe3ad16b72230967de01f640b7e4729b49fce",
  "summary": "Shipped Obsidian OKF and CSV export in memory",
  "operations": [
    {
      "op": "create_note",
      "entry_type": "decision",
      "title": "Obsidian OKF export shipped in memory",
      "body": "Commit `a84c2f91` on `main` added OKF bundle and RFC-4180 CSV table exports.",
      "sources": ["git-hook:memory@a84c2f91e04b7d21"],
      "quotes": ["feat(export): add Obsidian OKF bundle and RFC-4180 CSV table export"]
    }
  ],
  "clarifications": [],
  "created_operations": [],
  "created_at": "2026-12-28T16:10:45Z",
  "applied_at": null
}
```

---

### 2.4 Wearable Voice Transcript Uploader

A wearable sync service uploads an attached photo (optional) and/or transcribes audio via `POST /v1/transcribe`, then posts to `POST /v1/capture`:

```json
{
  "source_kind": "wearable-voice",
  "source_reference": "pendant-clip-20261228-174500",
  "format": "text",
  "content": "Note for the house renovation: Hardware Depot confirmed the dimmer switches arrive on 2027-01-04; remind me the morning before.",
  "attachment_refs": [
    "attachment:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
  ],
  "captured_at": "2026-12-28T17:45:00Z"
}
```

**Response (`201 Created`)**:

```json
{
  "id": "chg_01JFZA4C1N9V5B3M8K2Q6R7P0ZC",
  "status": "pending_review",
  "source_kind": "wearable-voice",
  "source_reference": "pendant-clip-20261228-174500",
  "raw_archive_hash": "sha256:ef2d127de37b942baad06145e54b0c619a1f22327b2ebbcfbec78f5564afe39d",
  "summary": "Hardware Depot dimmer switches arriving 2027-01-04 + reminder",
  "operations": [
    {
      "op": "create_note",
      "entry_type": "event",
      "title": "Dimmer switches delivery from Hardware Depot",
      "body": "Confirmed dimmer switches arrive on 2027-01-04.",
      "sources": [
        "wearable-voice:pendant-clip-20261228-174500",
        "attachment:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
      ],
      "quotes": ["Hardware Depot confirmed the dimmer switches arrive on 2027-01-04"]
    },
    {
      "op": "create_trigger",
      "title": "Check dimmer switch delivery prep",
      "condition": {
        "kind": "once",
        "at": "2027-01-03T09:00:00Z"
      },
      "delivery_mode": "push",
      "quotes": ["remind me the morning before"]
    }
  ],
  "clarifications": [],
  "created_operations": [],
  "created_at": "2026-12-28T17:45:01Z",
  "applied_at": null
}
```

---

### 2.5 DAS IoT Event Bridge

A distributed acoustic / sensor bridge (`das-iot`) forwards thresholded physical-world events (leak detection, utility outage, perimeter alert) as structured Markdown text:

```json
{
  "source_kind": "das-iot",
  "source_reference": "sensor-basement-valve/evt-20261228-1903",
  "format": "markdown",
  "content": "Alert from basement moisture sensor `sensor-basement-valve` at 2026-12-28T19:03:11Z: acoustic drip signature exceeded baseline (84 dB, duration 45s). Valve auto-shutoff triggered.",
  "captured_at": "2026-12-28T19:03:12Z"
}
```

**Response (`201 Created`)**:

```json
{
  "id": "chg_01JFZA9M6X2W8T4K1P5V9N3R0YD",
  "status": "pending_review",
  "source_kind": "das-iot",
  "source_reference": "sensor-basement-valve/evt-20261228-1903",
  "raw_archive_hash": "sha256:e7f6c011776e8db7cd330b54174fd76f7d0216b612387a5ffcfb81e6f0919683",
  "summary": "Basement moisture alert and auto-shutoff on 2026-12-28",
  "operations": [
    {
      "op": "create_note",
      "entry_type": "event",
      "title": "Basement moisture valve auto-shutoff",
      "body": "Acoustic drip signature (84 dB, 45s) triggered valve auto-shutoff at 2026-12-28T19:03:11Z.",
      "sources": ["das-iot:sensor-basement-valve/evt-20261228-1903"],
      "quotes": ["acoustic drip signature exceeded baseline (84 dB, duration 45s). Valve auto-shutoff triggered."]
    },
    {
      "op": "create_trigger",
      "title": "Inspect basement valve shutoff",
      "condition": {
        "kind": "once",
        "at": "2026-12-28T19:15:00Z"
      },
      "delivery_mode": "push",
      "quotes": ["Valve auto-shutoff triggered"]
    }
  ],
  "clarifications": [],
  "created_operations": [],
  "created_at": "2026-12-28T19:03:13Z",
  "applied_at": null
}
```

---

## 3. Operational Guidelines for Connector Authors

1. **Deterministic `source_reference`:** Always derive `source_reference` from the upstream system's immutable ID (SMS message ID, calendar UID + iCal sequence, Git SHA, sensor reading ID) so provenance entries remain traceable back to `<state-dir>/raw/`.
2. **Do not include secrets:** `POST /v1/capture` rejects payloads matching credential patterns (`400 Bad Request`). Strip bearer tokens, API keys, and OAuth secrets before forwarding commit messages, calendar descriptions, or sensor URLs.
3. **Structured numeric telemetry:** If an IoT or finance connector emits pure structured metrics without natural-language context, prefer calling `POST /v1/tables/{slug}/rows` directly for exact deterministic typing, and reserve `POST /v1/capture` for unstructured or mixed-entity text that benefits from extraction and `ChangeSet` review.
4. **Respect size limits:** Keep `content` within the server's `max_source_bytes` setting and each attachment within `25 MiB`.
