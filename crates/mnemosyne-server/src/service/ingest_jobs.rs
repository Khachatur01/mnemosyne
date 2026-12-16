//! Ingest in the background: a submitted source is checked and queued at
//! once; a worker takes jobs one at a time, oldest first, and runs the
//! model on them, recording progress after each part. Each part's proposals
//! reach the inbox as soon as it is read. A job can be cancelled while
//! queued, or stopped between parts while running; what it found stays.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use mnemosyne_core::SpaceId;
use mnemosyne_ingest::{IngestJob, IngestOptions, JobState, Progress, SourceInput, TursoJobQueue};
use mnemosyne_policy::{Operation, PrincipalKind};

use super::MnemosyneService;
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
        raw_space_id: &str,
        request: IngestRequest,
    ) -> Result<IngestJobView, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let source_kind = request.source_kind.to_string();
        let source_reference = request.source_reference.to_string();
        let audit_target = format!("ingest:{source_kind}:{source_reference}");
        let authenticated = self
            .authorize(raw_token, &space_id, Operation::WriteInbox, &audit_target)
            .await?;
        self.require_space(&space_id)?;
        let private = self.space_is_private(&space_id);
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
        let parts_total = self.pipeline.check_source(private, &source)?;
        let job = IngestJob {
            job_id: new_job_id()?,
            space_id,
            submitted_by: authenticated.principal.principal_id.clone(),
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

    /// The caller's ingest jobs, newest first; only those of `space` when given.
    pub async fn ingest_jobs(
        &self,
        raw_token: Option<&str>,
        query: IngestJobsQuery,
    ) -> Result<IngestJobsResponse, ServerError> {
        let principal_id = self.job_caller(raw_token).await?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let jobs = self
            .jobs
            .list(&principal_id, query.space.as_ref(), page.read_up_to())
            .await?;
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
        let principal_id = self.job_caller(raw_token).await?;
        Ok(job_view(&self.own_job(&principal_id, job_id).await?))
    }

    /// Cancels a queued job, or stops a running one after its current part.
    pub async fn cancel_ingest_job(
        &self,
        raw_token: Option<&str>,
        job_id: &str,
    ) -> Result<IngestJobView, ServerError> {
        let principal_id = self.job_caller(raw_token).await?;
        let mut job = self.own_job(&principal_id, job_id).await?;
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

    /// Someone who may ingest somewhere: jobs belong to whoever submitted them.
    async fn job_caller(&self, raw_token: Option<&str>) -> Result<String, ServerError> {
        let authenticated = self
            .policy
            .authenticate(raw_token, Operation::WriteInbox, None, Some("ingest-jobs"))
            .await?;
        Ok(authenticated.principal.principal_id)
    }

    async fn own_job(&self, principal_id: &str, job_id: &str) -> Result<IngestJob, ServerError> {
        self.jobs
            .get(job_id)
            .await?
            .filter(|job| job.submitted_by == principal_id)
            .ok_or_else(|| ServerError::NotFound(format!("no ingest job `{job_id}`")))
    }

    fn space_is_private(&self, space_id: &SpaceId) -> bool {
        self.runtime()
            .settings
            .space(space_id.as_str())
            .is_some_and(|space| space.private)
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
        // Access may have changed while the job waited.
        let submitter = self
            .policy
            .get_principal(&job.submitted_by)
            .await?
            .ok_or_else(|| ServerError::Forbidden("the submitter no longer exists".to_owned()))?;
        let may_write = match self
            .policy
            .get_membership(&job.space_id, &submitter.principal_id)
            .await?
        {
            Some(role) => self
                .policy
                .get_role(&role)
                .await?
                .is_some_and(|definition| definition.allows(Operation::WriteInbox)),
            None => false,
        };
        if !may_write {
            return Err(ServerError::Forbidden(format!(
                "`{}` may no longer propose entries in `{}`",
                submitter.principal_id, job.space_id
            )));
        }
        let repository = self.require_space(&job.space_id)?;
        let owner_names = if job.owner_names.is_empty() {
            self.runtime()
                .profiles
                .get(&job.space_id)
                .cloned()
                .unwrap_or_default()
                .owner_names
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
            force: job.force,
            progress: Some(progress_recorder(self.jobs.clone(), job.job_id.clone())),
        };
        let author = if submitter.kind == PrincipalKind::Agent {
            submitter.principal_id.clone()
        } else {
            job.submitted_by.clone()
        };
        Ok(self
            .pipeline
            .ingest_source(
                &self.space_target(&job.space_id, &repository),
                &author,
                source,
                &options,
            )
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
        space_id: job.space_id.clone(),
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
