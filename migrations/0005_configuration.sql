-- 0005_configuration.sql
-- Service configuration as an append-only list of revisions (the newest is in
-- force), and secrets sealed with the master key. Lives in its own file,
-- `config.turso`, apart from the index, policy and reminder databases.

CREATE TABLE IF NOT EXISTS configuration_revisions (
    revision INTEGER PRIMARY KEY,
    document TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_by TEXT NOT NULL,
    summary TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS secrets (
    name TEXT PRIMARY KEY,
    nonce_hex TEXT NOT NULL,
    ciphertext_hex TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL
);
