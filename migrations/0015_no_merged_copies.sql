-- A merged inbox proposal is now removed rather than archived, so no entry
-- names the entry it was merged into any more.

ALTER TABLE entries DROP COLUMN merged_into;
