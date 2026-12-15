-- 0003_reminders.sql
-- Per-user notification preferences, every reminder event the scheduler has
-- emitted (its id makes each reminder fire once), and per-channel delivery
-- attempts. Lives in the notify database, which is state, not a cache.

CREATE TABLE IF NOT EXISTS notification_preferences (
    principal_id TEXT PRIMARY KEY,
    preference_json TEXT NOT NULL,
    source TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS reminder_events (
    event_id TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL,
    space_id TEXT NOT NULL,
    entry_path TEXT NOT NULL,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_reminder_events_principal
    ON reminder_events (principal_id, created_at);

CREATE INDEX IF NOT EXISTS idx_reminder_events_entry
    ON reminder_events (space_id, entry_path);

CREATE TABLE IF NOT EXISTS reminder_deliveries (
    event_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    last_error TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (event_id, channel)
);

CREATE INDEX IF NOT EXISTS idx_reminder_deliveries_state
    ON reminder_deliveries (state, event_id);
