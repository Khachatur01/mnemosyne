//! Background capture job queue backed by `memory.turso`'s `capture_jobs` table.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use mnemosyne_store::{MemoryStore, StoreError};
use serde::{Deserialize, Serialize};

use crate::error::CaptureError;
use crate::pipeline::CaptureJobReport;
use crate::source::SourceFormat;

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

/// One multi-part capture job, and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureJob {
    pub job_id: String,
    pub source_kind: String,
    pub source_reference: String,
    pub format: SourceFormat,
    /// The source text; dropped once the job succeeds (kept on failure/cancellation for retry).
    #[serde(default)]
    pub content: Option<String>,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub owner_names: Vec<String>,
    #[serde(default)]
    pub force: bool,
    pub state: JobState,
    /// Parts captured so far, of `parts_total`.
    #[serde(default)]
    pub parts_done: usize,
    #[serde(default)]
    pub parts_total: usize,
    /// Someone asked to stop it; a running job stops after its current part.
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub report: Option<CaptureJobReport>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Background capture job store inside `memory.turso`.
pub struct CaptureJobStore {
    memory: Arc<MemoryStore>,
}

impl CaptureJobStore {
    pub fn new(memory: Arc<MemoryStore>) -> Self {
        Self { memory }
    }

    pub async fn open_in_memory() -> Result<Self, CaptureError> {
        let memory = Arc::new(MemoryStore::open_in_memory().await?);
        memory.migrate().await?;
        Ok(Self::new(memory))
    }

    /// Stores a job, new or changed.
    pub async fn put(&self, job: &CaptureJob) -> Result<(), CaptureError> {
        let job_json = serde_json::to_string(job).map_err(queue_error)?;
        self.memory
            .put_capture_job(&job.job_id, job.state.as_str(), job.created_at, &job_json)
            .await?;
        Ok(())
    }

    pub async fn get(&self, job_id: &str) -> Result<Option<CaptureJob>, CaptureError> {
        let Some(json) = self.memory.get_capture_job(job_id).await? else {
            return Ok(None);
        };
        serde_json::from_str(&json).map(Some).map_err(queue_error)
    }

    /// The jobs, newest first.
    pub async fn list(&self, limit: usize) -> Result<Vec<CaptureJob>, CaptureError> {
        let raw = self.memory.list_capture_jobs(limit).await?;
        raw.into_iter()
            .map(|json| serde_json::from_str(&json).map_err(queue_error))
            .collect()
    }

    /// Takes the oldest queued job and marks it running.
    pub async fn claim_next(&self, now: DateTime<Utc>) -> Result<Option<CaptureJob>, CaptureError> {
        let claimed = self
            .memory
            .claim_next_capture_job_with(|json| {
                let mut job: CaptureJob = serde_json::from_str(&json).map_err(store_queue_error)?;
                job.state = JobState::Running;
                job.started_at = Some(now);
                let updated = serde_json::to_string(&job).map_err(store_queue_error)?;
                Ok((job.state.as_str().to_owned(), updated))
            })
            .await?;
        claimed
            .map(|json| serde_json::from_str(&json).map_err(queue_error))
            .transpose()
    }

    /// Queues again the jobs that were running when the server stopped.
    pub async fn requeue_interrupted(&self) -> Result<usize, CaptureError> {
        Ok(self
            .memory
            .requeue_interrupted_capture_jobs_with(|json| {
                let mut job: CaptureJob = serde_json::from_str(&json).map_err(store_queue_error)?;
                job.state = JobState::Queued;
                job.parts_done = 0;
                job.started_at = None;
                let updated = serde_json::to_string(&job).map_err(store_queue_error)?;
                Ok((job.state.as_str().to_owned(), updated))
            })
            .await?)
    }

    /// Forgets finished jobs created before `before`.
    pub async fn prune(&self, before: DateTime<Utc>) -> Result<usize, CaptureError> {
        Ok(self.memory.prune_capture_jobs(before).await?)
    }
}

fn queue_error(error: impl std::fmt::Display) -> CaptureError {
    CaptureError::Queue(error.to_string())
}

fn store_queue_error(error: impl std::fmt::Display) -> StoreError {
    StoreError::InvalidInput(format!("capture job store: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(job_id: &str, created_at: DateTime<Utc>) -> CaptureJob {
        CaptureJob {
            job_id: job_id.to_owned(),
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
        let queue = CaptureJobStore::open_in_memory().await.unwrap();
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

        let listed = queue.list(10).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].job_id, "second", "newest first");
        assert_eq!(queue.list(1).await.unwrap().len(), 1);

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
