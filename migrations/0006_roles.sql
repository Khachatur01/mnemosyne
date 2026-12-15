-- 0006_roles.sql
-- Roles are data: a name, a description and the space operations it grants.
-- `owner` is built in and grants every space operation; the other seeded
-- roles are defaults an admin may change or remove, and admins add their own.

CREATE TABLE IF NOT EXISTS roles (
    name TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    operations_json TEXT NOT NULL,
    builtin INTEGER NOT NULL DEFAULT 0
);

INSERT OR IGNORE INTO roles (name, description, operations_json, builtin) VALUES
    ('owner', 'Everything in the space.', '["search","read","list_commitments","write_inbox","review_inbox","update_commitment","manage_space"]', 1),
    ('editor', 'Read, write, review the inbox and complete commitments.', '["search","read","list_commitments","write_inbox","review_inbox","update_commitment"]', 0),
    ('reader', 'Read only.', '["search","read","list_commitments"]', 0),
    ('agent-only', 'Read and propose to the inbox, never review.', '["search","read","list_commitments","write_inbox"]', 0);
