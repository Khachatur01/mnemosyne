-- An archived inbox proposal that was merged names the entry it went into
-- (`merged_into`), so the graph can join the two. Clearing the watermarks
-- rebuilds every space once, filling the column for entries already indexed.

ALTER TABLE entries ADD COLUMN merged_into TEXT;

DELETE FROM space_watermarks;
