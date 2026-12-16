//! Ingest in the background: a submitted source is checked and queued at
//! once; a worker takes jobs one at a time, oldest first, and runs the
//! model on them, recording progress after each part. Each part's proposals
//! reach the inbox as soon as it is read. A job can be cancelled while
//! queued, or stopped between parts while running; what it found stays.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use mnemosyne_ingest::{IngestJob, IngestOptions, JobState, Progress, SourceInput, TursoJobQueue};

use super::{MnemosyneService, OWNER};
use crate::api_types::{
    DEFAULT_PAGE_SIZE, IngestJobView, IngestJobsQuery, IngestJobsResponse, IngestRequest,
};
use crate::error::ServerError;
use crate::paging::Page;

/// Finished jobs are kept this long.
const JOB_HISTORY_DAYS: i64 = 90;
/// An idle worker looks at the queue at least this often.
const IDLE_CHECK: Duration = Duration::from_secs(60);

impl MnemosyneService {
    /// Checks a source and queues it for extraction; returns at once.
    pub async fn ingest(
        &self,
        raw_token: Option<&str>,
        request: IngestRequest,
    ) -> Result<IngestJobView, ServerError> {
        self.authenticate(raw_token)?;
        let source_kind = request.source_kind.to_string();
        let source_reference = request.source_reference.to_string();
        let content = request.content.into_string();
        let now = Utc::now();
        let source = SourceInput {
            source_kind: source_kind.clone(),
            source_reference: source_reference.clone(),
            format: request.format,
            payload: content.clone().into_bytes(),
            captured_at: request.captured_at.unwrap_or(now),
        };
        // Refuse now what extraction would refuse later.
        let parts_total = self.pipeline.check_source(&source)?;
        let job = IngestJob {
            job_id: new_job_id()?,
            source_kind,
            source_reference,
            format: request.format,
            content: Some(content),
            captured_at: source.captured_at,
            owner_names: request.owner_names.into_iter().map(String::from).collect(),
            force: request.force,
            state: JobState::Queued,
            parts_done: 0,
            parts_total,
            cancel_requested: false,
            report: None,
            error: None,
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.jobs.put(&job).await?;
        self.job_changes.notify_one();
        Ok(job_view(&job))
    }

    /// The ingest jobs, newest first.
    pub async fn ingest_jobs(
        &self,
        raw_token: Option<&str>,
        query: IngestJobsQuery,
    ) -> Result<IngestJobsResponse, ServerError> {
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let jobs = self.jobs.list(page.read_up_to()).await?;
        let (jobs, page) = page.cut(jobs);
        Ok(IngestJobsResponse {
            jobs: jobs.iter().map(job_view).collect(),
            page,
        })
    }

    pub async fn ingest_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<IngestJobView, ServerError> {
        self.authenticate(raw_token)?;
        Ok(job_view(&self.job(job_id).await?))
    }

    /// Cancels a queued job, or stops a running one after its current part.
    pub async fn cancel_ingest_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<IngestJobView, ServerError> {
        self.authenticate(raw_token)?;
        let mut job = self.job(job_id).await?;
        match job.state {
            JobState::Queued => {
                job.state = JobState::Cancelled;
                job.content = None;
                job.finished_at = Some(Utc::now());
            }
            JobState::Running => job.cancel_requested = true,
            finished => {
                return Err(ServerError::Conflict(format!(
                    "job `{job_id}` is {} already",
                    finished.as_str()
                )));
            }
        }
        self.jobs.put(&job).await?;
        Ok(job_view(&job))
    }

    async fn job(&self, job_id: &str) -> Result<IngestJob, ServerError> {
        self.jobs
            .get(job_id)
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("no ingest job `{job_id}`")))
    }

    /// Takes the oldest queued job and runs it. Returns `false` when the
    /// queue is empty.
    pub async fn process_next_ingest_job(&self) -> Result<bool, ServerError> {
        let Some(mut job) = self.jobs.claim_next(Utc::now()).await? else {
            return Ok(false);
        };
        let outcome = self.run_ingest_job(&job).await;
        let mut latest = self.jobs.get(&job.job_id).await?.unwrap_or(job);
        match outcome {
            Ok(report) => {
                // A stopped job keeps the report of the parts it read.
                (latest.state, latest.parts_done) = match report.stopped_after {
                    Some(parts_read) => (JobState::Cancelled, parts_read),
                    None => (JobState::Done, report.parts),
                };
                latest.parts_total = report.parts;
                latest.report = Some(report);
            }
            Err(error) => {
                latest.state = JobState::Failed;
                latest.error = Some(error.to_string());
            }
        }
        latest.content = None;
        latest.finished_at = Some(Utc::now());
        job = latest;
        self.jobs.put(&job).await?;
        Ok(true)
    }

    /// Runs every queued job, one after another (tests and tools).
    pub async fn process_ingest_queue(&self) -> Result<usize, ServerError> {
        let mut processed = 0;
        while self.process_next_ingest_job().await? {
            processed += 1;
        }
        Ok(processed)
    }

    async fn run_ingest_job(
        &self,
        job: &IngestJob,
    ) -> Result<mnemosyne_ingest::IngestReport, ServerError> {
        let owner_names = if job.owner_names.is_empty() {
            self.runtime().settings.owner_names.clone()
        } else {
            job.owner_names.clone()
        };
        let source = SourceInput {
            source_kind: job.source_kind.clone(),
            source_reference: job.source_reference.clone(),
            format: job.format,
            payload: job.content.clone().unwrap_or_default().into_bytes(),
            captured_at: job.captured_at,
        };
        let options = IngestOptions {
            owner_names,
            instructions: self.runtime().settings.instructions.extraction.clone(),
            force: job.force,
            progress: Some(progress_recorder(self.jobs.clone(), job.job_id.clone())),
        };
        Ok(self
            .pipeline
            .ingest_source(&self.vault(), OWNER, source, &options)
            .await?)
    }

    /// Forgets finished jobs older than the history kept.
    pub(crate) async fn prune_ingest_jobs(&self) -> Result<usize, ServerError> {
        Ok(self
            .jobs
            .prune(Utc::now() - chrono::Duration::days(JOB_HISTORY_DAYS))
            .await?)
    }
}

/// Records progress after each part and says whether to go on.
fn progress_recorder(jobs: Arc<TursoJobQueue>, job_id: String) -> Progress {
    Progress(Arc::new(move |done, total| {
        let jobs = jobs.clone();
        let job_id = job_id.clone();
        Box::pin(async move {
            let Ok(Some(mut job)) = jobs.get(&job_id).await else {
                return true;
            };
            if job.cancel_requested {
                return false;
            }
            job.parts_done = done;
            job.parts_total = total;
            // Progress is a convenience: failing to record it stops nothing.
            let _ = jobs.put(&job).await;
            true
        })
    }))
}

/// Runs ingest jobs until the task is dropped: one at a time, oldest first,
/// waking when a job is submitted.
pub async fn run_ingest_worker(service: Arc<MnemosyneService>) {
    loop {
        match service.process_next_ingest_job().await {
            Ok(true) => continue,
            Ok(false) => {
                if let Err(error) = service.prune_ingest_jobs().await {
                    eprintln!("ingest worker: {error}");
                }
                tokio::select! {
                    () = service.job_changes.notified() => {}
                    () = tokio::time::sleep(IDLE_CHECK) => {}
                }
            }
            Err(error) => {
                eprintln!("ingest worker: {error}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

fn job_view(job: &IngestJob) -> IngestJobView {
    IngestJobView {
        job_id: job.job_id.clone(),
        state: job.state.as_str().to_owned(),
        source_kind: job.source_kind.clone(),
        source_reference: job.source_reference.clone(),
        parts_done: job.parts_done,
        parts_total: job.parts_total,
        cancel_requested: job.cancel_requested,
        report: job.report.clone(),
        error: job.error.clone(),
        created_at: job.created_at,
        started_at: job.started_at,
        finished_at: job.finished_at,
    }
}

fn new_job_id() -> Result<String, ServerError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|error| ServerError::Config(format!("no randomness: {error}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
