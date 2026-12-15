-- 0002_policy_and_audit.sql
-- Principals (users and agents), per-space role assignments, hashed/scoped/revocable
-- bearer tokens, and the append-only security audit log.

CREATE TABLE IF NOT EXISTS principals (
    principal_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    principal_kind TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS space_memberships (
    space_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    role TEXT NOT NULL,
    granted_at TEXT NOT NULL,
    PRIMARY KEY (space_id, principal_id)
);

CREATE INDEX IF NOT EXISTS idx_space_memberships_principal
    ON space_memberships (principal_id, space_id);

CREATE TABLE IF NOT EXISTS api_tokens (
    token_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    principal_id TEXT NOT NULL,
    description TEXT,
    spaces_json TEXT NOT NULL,
    operations_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_api_tokens_hash
    ON api_tokens (token_hash);

CREATE INDEX IF NOT EXISTS idx_api_tokens_principal
    ON api_tokens (principal_id);

CREATE TABLE IF NOT EXISTS audit_log (
    audit_id INTEGER PRIMARY KEY,
    occurred_at TEXT NOT NULL,
    token_id TEXT,
    principal_id TEXT,
    space_id TEXT,
    operation TEXT NOT NULL,
    target_path TEXT,
    outcome TEXT NOT NULL,
    reason TEXT
);

CREATE INDEX IF NOT EXISTS idx_audit_log_space
    ON audit_log (space_id, audit_id);

CREATE INDEX IF NOT EXISTS idx_audit_log_token
    ON audit_log (token_id, audit_id);
