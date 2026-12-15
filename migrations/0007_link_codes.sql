-- 0007_link_codes.sql
-- One-time codes that link a chat account (a bot's user) to a service user.
-- Only the hash of a code is stored. A code works once, until it expires;
-- `scope_json` is the access the token minted on redemption may have (never
-- wider than the token that created the code). Lives in the notify database.

CREATE TABLE IF NOT EXISTS link_codes (
    code_hash TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_link_codes_expires
    ON link_codes (expires_at);
