-- 0010_ingest_jobs.sql
-- The ingest queue: sources waiting for, going through, or done with
-- extraction. `job_json` holds the whole job, including the source text
-- until it has been processed. `created_at` is RFC 3339 UTC with seconds
-- and `Z`, so text order is time order. Lives in jobs.turso.

CREATE TABLE IF NOT EXISTS ingest_jobs (
    job_id TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    submitted_by TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    job_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ingest_jobs_queue
    ON ingest_jobs (state, created_at);

CREATE INDEX IF NOT EXISTS idx_ingest_jobs_submitter
    ON ingest_jobs (submitted_by, created_at);
