-- 0014_single_user_reminders.sql
-- One owner and one vault: reminders no longer record a recipient or a
-- space. The owner's preference is the one a user set (else the newest);
-- recorded events and set reminders keep their history, and the service
-- re-keys events afterwards, so nothing already sent fires again. Unused
-- link codes are dropped. Lives in the notify database.

CREATE TABLE owner_preference (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    preference_json TEXT NOT NULL,
    source TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT INTO owner_preference (id, preference_json, source, updated_at)
    SELECT 1, preference_json, source, updated_at FROM notification_preferences
    ORDER BY source = 'user' DESC, updated_at DESC
    LIMIT 1;

DROP TABLE notification_preferences;

CREATE TABLE reminder_events_v14 (
    event_id TEXT PRIMARY KEY,
    entry_path TEXT NOT NULL,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

INSERT INTO reminder_events_v14 (event_id, entry_path, event_json, created_at)
    SELECT event_id, entry_path, event_json, created_at FROM reminder_events;

DROP TABLE reminder_events;

ALTER TABLE reminder_events_v14 RENAME TO reminder_events;

CREATE INDEX idx_reminder_events_created ON reminder_events (created_at);

CREATE INDEX idx_reminder_events_entry ON reminder_events (entry_path);

CREATE TABLE set_reminders_v14 (
    reminder_id TEXT PRIMARY KEY,
    reminder_json TEXT NOT NULL,
    state TEXT NOT NULL,
    next_fire_at TEXT,
    created_at TEXT NOT NULL
);

INSERT INTO set_reminders_v14 (reminder_id, reminder_json, state, next_fire_at, created_at)
    SELECT reminder_id, reminder_json, state, next_fire_at, created_at FROM set_reminders;

DROP TABLE set_reminders;

ALTER TABLE set_reminders_v14 RENAME TO set_reminders;

CREATE INDEX idx_set_reminders_next ON set_reminders (state, next_fire_at);

DROP TABLE link_codes;

CREATE TABLE link_codes (
    code_hash TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT
);

CREATE INDEX idx_link_codes_expires ON link_codes (expires_at);
