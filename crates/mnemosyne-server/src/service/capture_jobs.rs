//! Background multi-part capture jobs: a submitted source is checked and
//! queued at once in `memory.turso` (`capture_jobs`); a worker takes jobs one
//! at a time, oldest first, and runs the capture pipeline, recording progress
//! after each part. A job can be cancelled while queued, or stopped between
//! parts while running; any ChangeSets created so far stay.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use mnemosyne_capture::{
    CaptureBatchOptions, CaptureJob, CaptureJobReport, CaptureJobStore, JobState, Progress,
    SourceInput,
};

use super::MnemosyneService;
use crate::api_types::{
    CaptureBatchRequest, CaptureJobView, CaptureJobsQuery, CaptureJobsResponse, DEFAULT_PAGE_SIZE,
};
use crate::error::ServerError;
use crate::paging::Page;

/// Finished jobs are kept this long.
const JOB_HISTORY_DAYS: i64 = 90;
/// An idle worker looks at the queue at least this often.
const IDLE_CHECK: Duration = Duration::from_secs(60);

impl MnemosyneService {
    /// Checks a source and queues it for background capture; returns at once.
    pub async fn capture_batch(
        &self,
        raw_token: Option<&str>,
        request: CaptureBatchRequest,
    ) -> Result<CaptureJobView, ServerError> {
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
        // Refuse now what capture would refuse later.
        let parts_total = self.capture_pipeline.check_source(&source)?;
        let job = CaptureJob {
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

    /// Capture jobs, newest first.
    pub async fn capture_jobs(
        &self,
        raw_token: Option<&str>,
        query: CaptureJobsQuery,
    ) -> Result<CaptureJobsResponse, ServerError> {
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let jobs = self.jobs.list(page.read_up_to()).await?;
        let (jobs, page) = page.cut(jobs);
        Ok(CaptureJobsResponse {
            jobs: jobs.iter().map(job_view).collect(),
            page,
        })
    }

    pub async fn capture_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<CaptureJobView, ServerError> {
        self.authenticate(raw_token)?;
        Ok(job_view(&self.job(job_id).await?))
    }

    /// Cancels a queued job, or stops a running one after its current part.
    pub async fn cancel_capture_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<CaptureJobView, ServerError> {
        self.authenticate(raw_token)?;
        let mut job = self.job(job_id).await?;
        match job.state {
            JobState::Queued => {
                job.state = JobState::Cancelled;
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

    /// Re-queues a failed or cancelled capture job, resuming from `parts_done`.
    pub async fn retry_capture_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<CaptureJobView, ServerError> {
        self.authenticate(raw_token)?;
        let mut job = self.job(job_id).await?;
        if !matches!(job.state, JobState::Failed | JobState::Cancelled) {
            return Err(ServerError::Conflict(format!(
                "job `{job_id}` is {} and cannot be retried",
                job.state.as_str()
            )));
        }
        let Some(content) = job.content.as_deref() else {
            return Err(ServerError::Conflict(
                "job payload was already cleared; re-upload the source to capture it again"
                    .to_owned(),
            ));
        };
        let source = SourceInput {
            source_kind: job.source_kind.clone(),
            source_reference: job.source_reference.clone(),
            format: job.format,
            payload: content.as_bytes().to_vec(),
            captured_at: job.captured_at,
        };
        let parts_total = self.capture_pipeline.check_source(&source)?;
        job.state = JobState::Queued;
        job.parts_total = parts_total;
        job.error = None;
        job.cancel_requested = false;
        job.started_at = None;
        job.finished_at = None;
        self.jobs.put(&job).await?;
        self.job_changes.notify_one();
        Ok(job_view(&job))
    }

    async fn job(&self, job_id: &str) -> Result<CaptureJob, ServerError> {
        self.jobs
            .get(job_id)
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("no capture job `{job_id}`")))
    }

    /// Takes the oldest queued job and runs it. Returns `false` when the
    /// queue is empty.
    pub async fn process_next_capture_job(&self) -> Result<bool, ServerError> {
        let Some(mut job) = self.jobs.claim_next(Utc::now()).await? else {
            return Ok(false);
        };
        let outcome = self.run_capture_job(&job).await;
        let mut latest = self.jobs.get(&job.job_id).await?.unwrap_or(job);
        match outcome {
            Ok(report) => {
                // A stopped job keeps the report of the parts it read.
                (latest.state, latest.parts_done) = match report.stopped_after {
                    Some(parts_read) => (JobState::Cancelled, parts_read),
                    None => (JobState::Done, report.parts),
                };
                latest.parts_total = report.parts;
                latest.error = None;
                latest.report = Some(match latest.report.take() {
                    Some(prior) => merge_capture_reports(prior, report),
                    None => report,
                });
            }
            Err(failure) => {
                let (partial, error) = *failure;
                latest.state = JobState::Failed;
                latest.error = Some(error.to_string());
                if let Some(partial) = partial
                    && has_partial_progress(&partial, latest.parts_done)
                {
                    latest.report = Some(match latest.report.take() {
                        Some(prior) => merge_capture_reports(prior, partial),
                        None => partial,
                    });
                }
            }
        }
        if latest.state == JobState::Done {
            latest.content = None;
        }
        latest.finished_at = Some(Utc::now());
        job = latest;
        self.jobs.put(&job).await?;
        Ok(true)
    }

    /// Runs every queued job, one after another (tests and tools).
    pub async fn process_capture_queue(&self) -> Result<usize, ServerError> {
        let mut processed = 0;
        while self.process_next_capture_job().await? {
            processed += 1;
        }
        Ok(processed)
    }

    async fn run_capture_job(
        &self,
        job: &CaptureJob,
    ) -> Result<CaptureJobReport, Box<(Option<CaptureJobReport>, ServerError)>> {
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
        let options = CaptureBatchOptions {
            owner_names,
            instructions: self.runtime().settings.instructions.capture.clone(),
            force: job.force,
            start_part: job.parts_done,
            progress: Some(progress_recorder(self.jobs.clone(), job.job_id.clone())),
        };
        self.capture_pipeline
            .capture_batch_with_partial(source, &options)
            .await
            .map_err(|failure| {
                let (partial, error) = *failure;
                Box::new((partial, ServerError::from(error)))
            })
    }

    /// Forgets finished jobs older than the history kept.
    pub(crate) async fn prune_capture_jobs(&self) -> Result<usize, ServerError> {
        Ok(self
            .jobs
            .prune(Utc::now() - chrono::Duration::days(JOB_HISTORY_DAYS))
            .await?)
    }
}

/// Records progress after each part and says whether to go on.
fn progress_recorder(jobs: Arc<CaptureJobStore>, job_id: String) -> Progress {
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

/// Runs capture jobs until the task is dropped: one at a time, oldest first,
/// waking when a job is submitted.
pub async fn run_capture_worker(service: Arc<MnemosyneService>) {
    loop {
        match service.process_next_capture_job().await {
            Ok(true) => continue,
            Ok(false) => {
                if let Err(error) = service.prune_capture_jobs().await {
                    eprintln!("capture worker: {error}");
                }
                tokio::select! {
                    () = service.job_changes.notified() => {}
                    () = tokio::time::sleep(IDLE_CHECK) => {}
                }
            }
            Err(error) => {
                eprintln!("capture worker: {error}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

fn has_partial_progress(report: &CaptureJobReport, parts_done: usize) -> bool {
    parts_done > 0
        || !report.changeset_ids.is_empty()
        || report.operations_total > 0
        || !report.rejected.is_empty()
        || !report.warnings.is_empty()
}

fn merge_capture_reports(mut prior: CaptureJobReport, next: CaptureJobReport) -> CaptureJobReport {
    prior.raw_archive_hash = next.raw_archive_hash;
    prior.raw_already_archived = prior.raw_already_archived || next.raw_already_archived;
    prior.parts = prior.parts.max(next.parts);
    if next.extracted_by.is_some() {
        prior.extracted_by = next.extracted_by;
    }
    prior.operations_total += next.operations_total;
    prior.rejected.extend(next.rejected);
    prior.warnings.extend(next.warnings);
    for changeset_id in next.changeset_ids {
        if !prior.changeset_ids.contains(&changeset_id) {
            prior.changeset_ids.push(changeset_id);
        }
    }
    prior.stopped_after = next.stopped_after;
    prior
}

fn job_view(job: &CaptureJob) -> CaptureJobView {
    CaptureJobView {
        job_id: job.job_id.clone(),
        state: job.state.as_str().to_owned(),
        source_kind: job.source_kind.clone(),
        source_reference: job.source_reference.clone(),
        parts_done: job.parts_done,
        parts_total: job.parts_total,
        cancel_requested: job.cancel_requested,
        retryable: matches!(job.state, JobState::Failed | JobState::Cancelled)
            && job.content.is_some(),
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
