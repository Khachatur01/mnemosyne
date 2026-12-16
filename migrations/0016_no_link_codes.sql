-- 0016_no_link_codes.sql
-- The service no longer links chats: the Telegram bot pairs chats itself.
-- Lives in the notify database.

DROP INDEX IF EXISTS idx_link_codes_expires;
DROP TABLE IF EXISTS link_codes;
