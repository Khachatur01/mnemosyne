//! The ingest queue: sources are accepted at once and extracted later, one
//! at a time, by a worker. Jobs live in their own Turso file, so queued
//! work survives a restart; a job that was running when the server stopped
//! is queued again.

use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use mnemosyne_core::SpaceId;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::IngestError;
use crate::pipeline::IngestReport;
use crate::source::SourceFormat;

const MIGRATIONS: &[(i64, &str)] =
    &[(10, include_str!("../../../migrations/0010_ingest_jobs.sql"))];

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// One source to ingest into one space, and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestJob {
    pub job_id: String,
    pub space_id: SpaceId,
    /// Who submitted it; extraction runs with their access, checked again
    /// when it starts.
    pub submitted_by: String,
    pub source_kind: String,
    pub source_reference: String,
    pub format: SourceFormat,
    /// The source text; dropped once the job is finished.
    #[serde(default)]
    pub content: Option<String>,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub owner_names: Vec<String>,
    #[serde(default)]
    pub force: bool,
    pub state: JobState,
    /// Parts extracted so far, of `parts_total`.
    #[serde(default)]
    pub parts_done: usize,
    #[serde(default)]
    pub parts_total: usize,
    /// Someone asked to stop it; a running job stops after its current part.
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub report: Option<IngestReport>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// The queue's store.
pub struct TursoJobQueue {
    _database: Database,
    connection: Mutex<Connection>,
}

impl TursoJobQueue {
    pub async fn open(path: &Path) -> Result<Self, IngestError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(queue_error)?;
        }
        Self::open_location(&path.to_string_lossy()).await
    }

    pub async fn open_in_memory() -> Result<Self, IngestError> {
        Self::open_location(":memory:").await
    }

    async fn open_location(location: &str) -> Result<Self, IngestError> {
        let database = Builder::new_local(location)
            .build()
            .await
            .map_err(queue_error)?;
        let connection = database.connect().map_err(queue_error)?;
        let queue = Self {
            _database: database,
            connection: Mutex::new(connection),
        };
        queue.migrate().await?;
        Ok(queue)
    }

    async fn migrate(&self) -> Result<(), IngestError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await
            .map_err(queue_error)?;
        for &(version, script) in MIGRATIONS {
            let mut rows = connection
                .query(
                    "SELECT version FROM schema_migrations WHERE version = ?1",
                    [Value::Integer(version)],
                )
                .await
                .map_err(queue_error)?;
            if rows.next().await.map_err(queue_error)?.is_some() {
                continue;
            }
            drop(rows);
            for statement in script
                .lines()
                .filter(|line| !line.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
                .split(';')
                .map(str::trim)
                .filter(|statement| !statement.is_empty())
            {
                connection
                    .execute(statement, ())
                    .await
                    .map_err(queue_error)?;
            }
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [Value::Integer(version), Value::Text(sortable(Utc::now()))],
                )
                .await
                .map_err(queue_error)?;
        }
        Ok(())
    }

    /// Stores a job, new or changed.
    pub async fn put(&self, job: &IngestJob) -> Result<(), IngestError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "INSERT INTO ingest_jobs (job_id, space_id, submitted_by, state, created_at, job_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(job_id) DO UPDATE SET
                    state = excluded.state,
                    job_json = excluded.job_json",
                [
                    Value::Text(job.job_id.clone()),
                    Value::Text(job.space_id.as_str().to_owned()),
                    Value::Text(job.submitted_by.clone()),
                    Value::Text(job.state.as_str().to_owned()),
                    Value::Text(sortable(job.created_at)),
                    Value::Text(serde_json::to_string(job).map_err(queue_error)?),
                ],
            )
            .await
            .map_err(queue_error)?;
        Ok(())
    }

    pub async fn get(&self, job_id: &str) -> Result<Option<IngestJob>, IngestError> {
        Ok(self
            .jobs_where(
                "job_id = ?1",
                vec![Value::Text(job_id.to_owned())],
                "created_at",
            )
            .await?
            .into_iter()
            .next())
    }

    /// Someone's jobs, newest first; only those in `space` when given.
    pub async fn list(
        &self,
        submitted_by: &str,
        space: Option<&SpaceId>,
        limit: usize,
    ) -> Result<Vec<IngestJob>, IngestError> {
        let mut jobs = self
            .jobs_where(
                "submitted_by = ?1 AND (?2 IS NULL OR space_id = ?2)",
                vec![
                    Value::Text(submitted_by.to_owned()),
                    space.map_or(Value::Null, |space| Value::Text(space.as_str().to_owned())),
                ],
                "created_at DESC, job_id",
            )
            .await?;
        jobs.truncate(limit);
        Ok(jobs)
    }

    /// Takes the oldest queued job and marks it running.
    pub async fn claim_next(&self, now: DateTime<Utc>) -> Result<Option<IngestJob>, IngestError> {
        let Some(mut job) = self
            .jobs_where("state = 'queued'", Vec::new(), "created_at, job_id")
            .await?
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        job.state = JobState::Running;
        job.started_at = Some(now);
        self.put(&job).await?;
        Ok(Some(job))
    }

    /// Queues again the jobs that were running when the server stopped.
    pub async fn requeue_interrupted(&self) -> Result<usize, IngestError> {
        let running = self
            .jobs_where("state = 'running'", Vec::new(), "created_at")
            .await?;
        for mut job in running.iter().cloned() {
            job.state = JobState::Queued;
            job.parts_done = 0;
            job.started_at = None;
            self.put(&job).await?;
        }
        Ok(running.len())
    }

    /// Forgets finished jobs created before `before`.
    pub async fn prune(&self, before: DateTime<Utc>) -> Result<usize, IngestError> {
        let connection = self.connection.lock().await;
        let removed = connection
            .execute(
                "DELETE FROM ingest_jobs
                 WHERE state IN ('done', 'failed', 'cancelled') AND created_at < ?1",
                [Value::Text(sortable(before))],
            )
            .await
            .map_err(queue_error)?;
        Ok(removed as usize)
    }

    async fn jobs_where(
        &self,
        filter: &str,
        parameters: Vec<Value>,
        order: &str,
    ) -> Result<Vec<IngestJob>, IngestError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                &format!("SELECT job_json FROM ingest_jobs WHERE {filter} ORDER BY {order}"),
                parameters,
            )
            .await
            .map_err(queue_error)?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next().await.map_err(queue_error)? {
            let json: String = row.get(0).map_err(queue_error)?;
            jobs.push(serde_json::from_str(&json).map_err(queue_error)?);
        }
        Ok(jobs)
    }
}

/// A UTC time whose text order is time order.
fn sortable(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn queue_error(error: impl std::fmt::Display) -> IngestError {
    IngestError::Queue(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(job_id: &str, created_at: DateTime<Utc>) -> IngestJob {
        IngestJob {
            job_id: job_id.to_owned(),
            space_id: SpaceId::new("home").unwrap(),
            submitted_by: "alice".to_owned(),
            source_kind: "note".to_owned(),
            source_reference: job_id.to_owned(),
            format: SourceFormat::Text,
            content: Some("text".to_owned()),
            captured_at: created_at,
            owner_names: Vec::new(),
            force: false,
            state: JobState::Queued,
            parts_done: 0,
            parts_total: 0,
            cancel_requested: false,
            report: None,
            error: None,
            created_at,
            started_at: None,
            finished_at: None,
        }
    }

    #[tokio::test]
    async fn jobs_are_taken_oldest_first_and_resumed_after_a_stop() {
        let queue = TursoJobQueue::open_in_memory().await.unwrap();
        let start = Utc::now();
        queue
            .put(&job("second", start + chrono::Duration::seconds(1)))
            .await
            .unwrap();
        queue.put(&job("first", start)).await.unwrap();

        let claimed = queue.claim_next(start).await.unwrap().unwrap();
        assert_eq!(claimed.job_id, "first");
        assert_eq!(claimed.state, JobState::Running);
        // The server stops while "first" runs: it is queued again.
        assert_eq!(queue.requeue_interrupted().await.unwrap(), 1);
        assert_eq!(
            queue.claim_next(start).await.unwrap().unwrap().job_id,
            "first"
        );
        assert_eq!(
            queue.claim_next(start).await.unwrap().unwrap().job_id,
            "second"
        );
        assert!(queue.claim_next(start).await.unwrap().is_none());

        let listed = queue.list("alice", None, 10).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].job_id, "second", "newest first");
        assert!(queue.list("bob", None, 10).await.unwrap().is_empty());

        let mut finished = queue.get("first").await.unwrap().unwrap();
        finished.state = JobState::Done;
        queue.put(&finished).await.unwrap();
        assert_eq!(
            queue
                .prune(start + chrono::Duration::days(1))
                .await
                .unwrap(),
            1
        );
        assert!(queue.get("first").await.unwrap().is_none());
    }
}
