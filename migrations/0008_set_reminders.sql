-- 0008_set_reminders.sql
-- Reminders people set for themselves (or an agent for the person it works
-- for): once, or on a cron schedule. `next_fire_at` is RFC 3339 UTC with
-- seconds and `Z`, so text order is time order; it is NULL once a reminder
-- is finished or cancelled. Lives in the notify database.

CREATE TABLE IF NOT EXISTS set_reminders (
    reminder_id TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL,
    reminder_json TEXT NOT NULL,
    state TEXT NOT NULL,
    next_fire_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_set_reminders_next
    ON set_reminders (state, next_fire_at);

CREATE INDEX IF NOT EXISTS idx_set_reminders_principal
    ON set_reminders (principal_id, state);
