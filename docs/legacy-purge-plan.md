# Mnemosyne v2 — Legacy Code Purge & Naming Unification Plan

> **Directive (owner, 2026-12-28):** Walk through the entire project, find and replace all old v1 names and concepts, and delete every piece of legacy code. No legacy compatibility shims, no dead code, no `ingest`/`inbox`/`set_reminders` leftovers.

---

## 1. Remove Legacy Reminders System (`set_reminders`, `notify.turso`, `/v1/reminders*`)

- **Delete files:**
  - `crates/mnemosyne-server/src/service/reminders.rs`
  - `crates/mnemosyne-server/tests/reminders_and_deadlines.rs`
  - `crates/mnemosyne-notify/src/store.rs`
  - `crates/mnemosyne-notify/src/planner.rs`
  - `crates/mnemosyne-notify/src/dispatch.rs`
  - `crates/mnemosyne-notify/tests/store_and_delivery.rs`
- **Keep in `mnemosyne-notify` (pure domain + delivery channels only):**
  - `trigger.rs`, `cron.rs`, `channel.rs` (drop legacy `deliver(&ReminderEvent)` — keep only `deliver_attention(&AttentionEvent)`), `model.rs` (keep `NotificationPreference`, `DeliveryOutcome`, `DeliveryRecord`, `DeliveryStatus`, drop `ReminderEvent`, `SetReminder`, `Deadline`, `ReminderSchedule`, `ReminderSlot`, `ReminderState`), `error.rs`, `lib.rs`.
- **Move preference & attention-event handlers into `crates/mnemosyne-server/src/service/triggers.rs`:**
  - `GET/PUT /v1/notifications/preferences` (MCP: `notification_preferences`, replacing `reminder_settings`).
  - `GET /v1/attention/events` (MCP: `list_attention_events`) — lists recent `attention_events` + delivery outcomes from `memory.turso`.
- **Delete all `/v1/reminders*` REST routes & MCP tools** (`list_reminders`, `set_reminder`, `upcoming_reminders`, `cancel_reminder`, `finish_reminder`, `snooze_reminder`, `reminder_done`).
- **Remove `notify.turso` entirely:** `ServerConfig` no longer takes/creates `notify_db_path`; everything lives in `memory.turso`.

---

## 2. Unify `ingest` -> `capture` & Consolidate `capture_jobs` into `memory.turso`

- **Rename crate:** `crates/mnemosyne-ingest` -> `crates/mnemosyne-capture` (update workspace `Cargo.toml` and all crate dependencies).
- **Delete dead v1 modules & types:**
  - Delete `inbox.rs` and `proposal.rs` (`ProposedEntry`, `ConflictCheck`, `CheckedRelation`, `DuplicateReason`, `inbox_path`).
  - Delete `EntryStatus::Inbox` from `crates/mnemosyne-core/src/lifecycle.rs` (remaining states: `Active`, `Contested`, `Stale`, `Archived`).
  - Clean `crates/mnemosyne-llm/src/prompts.rs`: remove unused v1 extraction / conflict-check / merge-draft prompts; keep only shared nonce-fencing & formatting helpers used by `capture.rs` and `analyze.rs`.
- **Move `capture_jobs` table into `migrations/0001_memory_v2.sql` (`memory.turso`):**
  - Remove separate `jobs.turso` database! `<state-dir>` now holds ONLY: `memory.turso`, `config.turso`, `attachments/`, `raw/`, `master.key`, `admin.token`.
  - Rename `TursoJobQueue` -> `CaptureJobStore` (backed by `memory.turso`'s `capture_jobs` table), `IngestJob` -> `CaptureJob`, `IngestReport` -> `CaptureJobReport` (clean fields: `raw_archive_hash`, `parts`, `changeset_ids`, `operations_total`, `stopped_after` — no `ProposedEntry` / `inbox_path`!), `IngestSettings` -> `CaptureSettings`, `IngestError` -> `CaptureError`, `IngestPipeline` -> merged cleanly with `CapturePipeline`.
- **Rename REST routes, MCP tools & service files:**
  - `service/ingest_jobs.rs` -> `service/capture_jobs.rs`
  - `POST /v1/capture` (`capture`) — synchronous capture -> `ChangeSet`
  - `POST /v1/capture/batch` (`capture_batch`, replaces `/v1/ingest`) — async multi-part capture job
  - `POST /v1/capture/file` (`capture_file`, replaces `/v1/ingest/file`) — async multi-part file capture (`.txt`, `.md`, `.json`, `.pdf`, `.docx`, audio)
  - `GET /v1/capture/jobs` (`capture_jobs`)
  - `GET /v1/capture/jobs/{job_id}` (`capture_job`)
  - `DELETE /v1/capture/jobs/{job_id}` (`cancel_capture_job`)
  - `POST /v1/capture/jobs/{job_id}/retry` (`retry_capture_job`)

---

## 3. Purge Legacy Compat Shims, Settings Names & Old Client Paths

- **`mnemosyne-core`, `mnemosyne-llm`, `mnemosyne-server/src/settings.rs`:**
  - Remove `StoredTaskRoutes`, `StoredEntryType`, and legacy serde aliases (`alias = "extract"`, `alias = "kind"`, `alias = "ingest"`, etc.).
  - Rename `Settings.ingest` -> `Settings.capture`, `Settings.reminders` -> `Settings.triggers`, `Instructions.extraction` -> `Instructions.capture`, `AdminAction::UpdateIngest` -> `AdminAction::UpdateCapture`, `AdminAction::UpdateReminders` -> `AdminAction::UpdateTriggers` (keep `AdminAction` clean and uniform).
  - Remove `reminders_available` from `/v1/session` (replace with `triggers_available` or always-on capability flags).
- **`mnemosyne-llm/src/agent.rs` (`ASSISTANT_TOOLS`):**
  - Update Assistant tool allow-list strictly to v2 tools (`search`, `get_entry`, `entity_dossier`, `entity_history`, `resolve_entity`, `list_tables`, `query_tables`, `capture`, `list_changesets`, `create_trigger`, `list_triggers`, `done_trigger`, `snooze_trigger`, `get_briefing`, `ask_world`).
- **`mnemosyne-cli`:**
  - Remove legacy `ingest`, `ingest-file`, `ingest-jobs`, `ingest-job`, `ingest-cancel`, `ingest-retry`, `reminders`, `remind`, `upcoming`, `snooze`, `done`, and top-level `resolve`/`merge`/`history` aliases.
  - Use clean v2 commands: `capture`, `capture-batch`, `capture-file`, `capture-jobs`, `capture-job`, `capture-cancel`, `capture-retry`, `entity {resolve,merge,dossier,history}`, `trigger {list,create,get,done,snooze,dismiss}`, `brief`, `notify {show,set}`, `attention`.
- **`mnemosyne-web`:**
  - Remove `LEGACY_REDIRECTS` from `assets/app.js`.
  - Update `assets/views/today.js` & `assets/views/settings.js` to call `/v1/capture/file`, `/v1/capture/jobs*`, `/v1/attention/events`, `update_capture`, `update_triggers`, and label them **"Bulk File Capture"** / **"Capture Jobs"** / **"Triggers & Notifications"**.
- **`mnemosyne-telegram`:**
  - Remove all legacy `ReminderNotice` / `/v1/reminders*` / `/reminders` / `/inbox` / `/ingest` references.
  - Use `/v1/capture`, `/v1/capture/file`, `/v1/triggers`, `/v1/briefing`, bot commands `/capture`, `/changesets`, `/triggers`, `/brief`, and push webhook `/attention` (handling `AttentionEvent` only).
- **Docs & NixOS (`README.md`, `AGENTS.md`, `docs/*`, `deploy/vm-test.nix`):**
  - Update all docs and `deploy/vm-test.nix` to match the zero-legacy v2 surface (verify `<state-dir>` contains only `memory.turso`, `config.turso`, `attachments/`, `raw/`, `master.key`, `admin.token` — no `jobs.turso`, no `notify.turso`, no `vault/`).
  - Run full validation: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `git diff --check`, and `nix flake check`.
