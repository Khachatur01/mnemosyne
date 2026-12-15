-- 0004_admin_and_token_scope.sql
-- Server administrators (user principals allowed to change configuration and
-- access) and tokens that cover every space the principal is a member of,
-- including spaces created later.

ALTER TABLE principals ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0;

ALTER TABLE api_tokens ADD COLUMN all_spaces INTEGER NOT NULL DEFAULT 0;
