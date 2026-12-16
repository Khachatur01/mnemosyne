-- 0013_single_user_jobs.sql
-- One owner and one vault: jobs no longer record a space or a submitter.
-- The table is made again, which drops the history of earlier jobs.
-- Lives in jobs.turso.

DROP TABLE IF EXISTS ingest_jobs;

CREATE TABLE ingest_jobs (
    job_id TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    job_json TEXT NOT NULL
);

CREATE INDEX idx_ingest_jobs_queue ON ingest_jobs (state, created_at);

CREATE INDEX idx_ingest_jobs_created ON ingest_jobs (created_at);
