use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliError, CliIngestJob, CliIngestRequest,
    CliMergeDraftRequest, CliNotificationPreferenceUpdate, CliNotificationPreferenceView, CliPage,
    CliProposalOutcome, CliReviewDecision, CliReviewInboxRequest, CliSearchRequest,
    CliSourceFormat, CliWriteInboxRequest, MnemosyneRestClient,
};
use mnemosyne_core::{ClaimAttribution, SpaceId};

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne-cli",
    version,
    about = "Command-line client for the memory service REST API"
)]
struct CliArgs {
    /// Base URL of the mnemosyne-server instance.
    #[arg(
        long,
        env = "MNEMOSYNE_URL",
        default_value = "http://127.0.0.1:8080",
        global = true
    )]
    url: String,

    /// Raw bearer token (prefer MNEMOSYNE_TOKEN or --token-file to avoid process-list exposure).
    #[arg(long, env = "MNEMOSYNE_TOKEN", global = true)]
    token: Option<String>,

    /// Path to a file containing the raw bearer token.
    #[arg(long, env = "MNEMOSYNE_TOKEN_FILE", global = true)]
    token_file: Option<PathBuf>,

    /// Print raw JSON responses instead of formatted human text.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

/// Which page of a long list to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Args)]
struct PageArgs {
    /// How many items to show (1 to 500).
    #[arg(long)]
    limit: Option<usize>,
    /// Skip this many items; a listing with more says which offset is next.
    #[arg(long)]
    offset: Option<usize>,
}

impl From<PageArgs> for CliPage {
    fn from(page: PageArgs) -> Self {
        Self {
            limit: page.limit,
            offset: page.offset,
        }
    }
}

/// A job's state, and its report once done.
fn print_ingest_job(job: &CliIngestJob) {
    println!(
        "Job {} into `{}`: {} ({}/{} parts)",
        job.job_id, job.space_id, job.state, job.parts_done, job.parts_total
    );
    if let Some(error) = &job.error {
        println!("! {error}");
    }
    let Some(report) = &job.report else {
        return;
    };
    if report.already_ingested {
        println!(
            "Already ingested (raw {}); ingest with --force to extract again.",
            report.raw_content_id
        );
        return;
    }
    println!(
        "Extracted with {}: {} proposed, {} duplicate(s), {} rejected",
        report.extracted_by.as_deref().unwrap_or("no model"),
        report.proposed.len(),
        report.duplicates.len(),
        report.rejected.len()
    );
    for entry in &report.proposed {
        println!(
            "- `{}` ({}): {}",
            entry.inbox_path, entry.entry_type, entry.title
        );
        for path in &entry.conflicts_with {
            println!("    contradicts `{path}`");
        }
    }
    for duplicate in &report.duplicates {
        println!(
            "= {} (already in `{}`, {})",
            duplicate.title, duplicate.existing_path, duplicate.reason
        );
    }
    for rejected in &report.rejected {
        println!(
            "x part {}: {} ({})",
            rejected.part,
            rejected.title.as_deref().unwrap_or("whole answer"),
            rejected.reason
        );
    }
    for warning in &report.warnings {
        println!("! {warning}");
    }
}

/// Tells how to see the next page when there is one.
fn print_next_page(next_offset: Option<usize>) {
    if let Some(next_offset) = next_offset {
        println!("More: add --offset {next_offset}");
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Search reviewed knowledge entries across authorized spaces.
    Search {
        /// Free-text search query.
        query: String,
        /// Restrict search to one or more spaces (repeatable).
        #[arg(long = "space")]
        spaces: Vec<SpaceId>,
        /// Filter by OKF entry type (repeatable).
        #[arg(long = "type")]
        entry_types: Vec<String>,
        #[arg(long)]
        include_inbox: bool,
        #[arg(long)]
        include_archived: bool,
        /// Rank staleness as of this date (default: today).
        #[arg(long = "as-of")]
        as_of_date: Option<NaiveDate>,
        #[command(flatten)]
        page: PageArgs,
    },

    /// Read a full OKF entry (or `index.md`) and its link neighborhood.
    Read { space: SpaceId, path: String },

    /// Propose a new memory entry into a space's review inbox.
    Remember {
        #[arg(long)]
        space: SpaceId,
        #[arg(long = "type")]
        entry_type: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
        #[arg(long)]
        attribution: Option<ClaimAttribution>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        target_path: Option<String>,
        #[arg(long)]
        stale_after: Option<NaiveDate>,
        #[arg(long)]
        due: Option<NaiveDate>,
        /// For a type with due dates: the only person reminded (id or display name).
        #[arg(long)]
        assignee: Option<String>,
        /// Another frontmatter field, `KEY=VALUE` (VALUE is JSON or text; repeatable).
        #[arg(long = "extra", value_parser = parse_extra_field)]
        extra: Vec<(String, serde_json::Value)>,
    },

    /// Queue a file (or stdin) for extraction into the inbox; returns at once.
    Ingest {
        #[arg(long)]
        space: SpaceId,
        /// File to ingest; omit or pass `-` to read stdin.
        path: Option<PathBuf>,
        /// Kind of source recorded as provenance.
        #[arg(long, default_value = "cli")]
        source_kind: String,
        /// Locator recorded as provenance (default: the file name).
        #[arg(long)]
        source_reference: Option<String>,
        #[arg(long, value_enum, default_value_t = CliSourceFormat::Text)]
        format: CliSourceFormat,
        /// A name the owner goes by in the source (repeatable).
        #[arg(long = "owner")]
        owner_names: Vec<String>,
        /// When the material was written (RFC 3339, such as `2026-12-01T09:00:00Z`);
        /// relative dates in it are resolved against this.
        #[arg(long)]
        captured_at: Option<chrono::DateTime<chrono::Utc>>,
        /// Extract again even if this exact content was ingested before.
        #[arg(long)]
        force: bool,
    },

    /// List or review pending inbox proposals in a space.
    Inbox {
        #[command(subcommand)]
        action: InboxCommand,
    },

    /// List commitment entries across authorized spaces.
    Commitments {
        #[arg(long = "space")]
        spaces: Vec<SpaceId>,
        #[arg(long)]
        include_inbox: bool,
        #[arg(long)]
        include_archived: bool,
        /// Also list commitments marked done.
        #[arg(long)]
        include_completed: bool,
        #[command(flatten)]
        page: PageArgs,
    },

    /// Mark a commitment done (no more reminders), or reopen it.
    Complete {
        space: SpaceId,
        path: String,
        /// Date it was done (default: today).
        #[arg(long = "on")]
        completed_on: Option<NaiveDate>,
        #[arg(long, conflicts_with = "completed_on")]
        reopen: bool,
    },

    /// The knowledge graph: entries and the wikilinks between them.
    Graph {
        /// Only these spaces (repeatable; default: all you may read).
        #[arg(long = "space")]
        spaces: Vec<SpaceId>,
        #[arg(long)]
        include_inbox: bool,
        #[arg(long)]
        include_archived: bool,
    },

    /// Your ingest jobs, newest first.
    IngestJobs {
        /// Only jobs for this space.
        #[arg(long)]
        space: Option<SpaceId>,
        #[command(flatten)]
        page: PageArgs,
    },

    /// One ingest job: its state, progress and, when done, the report.
    IngestJob { job_id: String },

    /// Cancel a queued ingest job, or stop a running one after its current part.
    CancelIngest { job_id: String },

    /// Set a reminder for yourself: after a wait, at a time, or on a schedule.
    Remind {
        message: String,
        /// A wait: `10m`, `2h30m`, `3d`, `1w`.
        #[arg(long = "in", conflicts_with_all = ["at", "cron"])]
        wait: Option<String>,
        /// A time: `2026-12-16T18:30` (your time zone) or with an offset.
        #[arg(long, conflicts_with = "cron")]
        at: Option<String>,
        /// A repeating schedule: `"45 9 * * MON-FRI"`.
        #[arg(long)]
        cron: Option<String>,
        /// Time zone for `--at` or `--cron` (default: yours).
        #[arg(long)]
        timezone: Option<String>,
        /// An entry it is about: `space/path`.
        #[arg(long)]
        link: Option<String>,
        /// Channels to use instead of your reminder channels (repeatable).
        #[arg(long = "channel")]
        channels: Vec<String>,
    },

    /// Reminders to come: those you set, and entries' schedules.
    Upcoming {
        #[command(flatten)]
        page: PageArgs,
    },

    /// Cancel a reminder you set (its id from `upcoming`).
    CancelReminder { reminder_id: String },

    /// Bring a sent reminder back later (its id from `reminders`).
    Snooze {
        event_id: String,
        /// How long: `10m` (default), `1h`, ...
        #[arg(long = "in")]
        wait: Option<String>,
    },

    /// Mark a sent reminder done.
    Done { event_id: String },

    /// Show your recent reminders and how they were delivered.
    Reminders {
        #[command(flatten)]
        page: PageArgs,
    },

    /// Show or change your reminder settings.
    Notify {
        #[command(subcommand)]
        action: NotifyCommand,
    },

    /// Make a one-time code (valid 15 minutes) that links a chat account,
    /// such as Telegram, to you: send it to the bot as `/link CODE`.
    Link,

    /// Show who the token belongs to, its spaces and what it may do.
    Whoami,

    /// Server configuration and access (admins only).
    Admin {
        #[command(subcommand)]
        action: AdminCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
    /// Show spaces, people, tokens, models and reminder channels.
    Show,
    /// Make one change, given as JSON such as
    /// `{"action": "put_space", "space_id": "family"}`; `-` reads stdin.
    Apply { action: String },
    /// The models a provider offers, to pick one for `route_task`.
    Models { provider: String },
    /// Configuration revisions, newest first.
    History {
        #[command(flatten)]
        page: PageArgs,
    },
    /// The security audit log, newest first.
    Audit {
        #[command(flatten)]
        page: PageArgs,
        /// Only denied requests.
        #[arg(long)]
        denied: bool,
        /// Only requests about this space.
        #[arg(long)]
        space: Option<SpaceId>,
    },
}

#[derive(Debug, Subcommand)]
enum NotifyCommand {
    /// Show your current reminder settings.
    Show,
    /// Change reminder settings; options left out keep their value.
    Set {
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        #[arg(long)]
        disable: bool,
        /// Delivery channel (repeat for several).
        #[arg(long = "channel")]
        channels: Vec<String>,
        /// Deliver to no channel (reminders are only listed).
        #[arg(long, conflicts_with = "channels")]
        no_channels: bool,
        /// Days before the due date, such as `7,1`.
        #[arg(long, value_delimiter = ',')]
        lead_days: Option<Vec<u32>>,
        #[arg(long)]
        remind_on_due_date: Option<bool>,
        /// Repeat overdue reminders every N days (0: once).
        #[arg(long)]
        overdue_every: Option<u32>,
        /// Stop overdue reminders N days after the due date.
        #[arg(long)]
        overdue_horizon: Option<u32>,
        /// Local delivery time, `HH:MM`.
        #[arg(long = "at")]
        deliver_at: Option<String>,
        /// IANA timezone, such as `Asia/Yerevan`.
        #[arg(long)]
        timezone: Option<String>,
        /// Only remind about this space (repeat for several).
        #[arg(long = "space")]
        spaces: Vec<SpaceId>,
        /// Remind about every space you can read.
        #[arg(long, conflicts_with = "spaces")]
        all_spaces: bool,
    },
}

#[derive(Debug, Subcommand)]
enum InboxCommand {
    /// List pending inbox items in a space.
    List {
        space: SpaceId,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Promote an inbox item to `active` (optionally editing fields or destination path).
    Accept {
        space: SpaceId,
        inbox_path: String,
        #[arg(long)]
        destination: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long = "type")]
        entry_type: Option<String>,
        #[arg(long)]
        stale_after: Option<NaiveDate>,
    },
    /// Change an inbox item and keep it in the inbox.
    Edit {
        space: SpaceId,
        inbox_path: String,
        #[arg(long)]
        destination: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long = "type")]
        entry_type: Option<String>,
        #[arg(long)]
        stale_after: Option<NaiveDate>,
    },
    /// Fold an inbox item into an existing entry and archive it.
    Merge {
        space: SpaceId,
        inbox_path: String,
        /// Existing entry to merge into.
        #[arg(long = "into")]
        merge_into: String,
        /// Full merged body (default: append the item's body).
        #[arg(long)]
        body: Option<String>,
    },
    /// Have the space's chat model combine an inbox item with an existing
    /// entry and print the draft; nothing changes. Pass it to `merge --body`.
    DraftMerge {
        space: SpaceId,
        inbox_path: String,
        /// Existing entry to merge into.
        #[arg(long = "into")]
        merge_into: String,
    },
    /// Reject an inbox item, moving it to `archive/`.
    Reject { space: SpaceId, inbox_path: String },
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = CliArgs::parse();
    if let Err(error) = execute(args).await {
        eprintln!("error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn resolve_token(args: &CliArgs) -> Result<String, CliError> {
    if let Some(direct) = args
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(direct.to_owned());
    }
    if let Some(path) = &args.token_file {
        let content = fs::read_to_string(path).map_err(|error| {
            CliError::Config(format!(
                "unable to read token file `{}`: {error}",
                path.display()
            ))
        })?;
        return Ok(content.trim().to_owned());
    }
    Err(CliError::Config(
        "missing authentication token (provide --token, --token-file, or MNEMOSYNE_TOKEN)"
            .to_owned(),
    ))
}

async fn execute(args: CliArgs) -> Result<(), CliError> {
    let bearer_token = resolve_token(&args)?;
    let client = MnemosyneRestClient::new(&args.url, bearer_token)?;
    let output_json = args.json;

    match args.command {
        Command::Search {
            query,
            spaces,
            entry_types,
            include_inbox,
            include_archived,
            as_of_date,
            page,
        } => {
            let response = client
                .search(&CliSearchRequest {
                    query,
                    spaces,
                    entry_types,
                    include_inbox,
                    include_archived,
                    as_of_date,
                    limit: page.limit,
                    offset: page.offset,
                })
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if response.hits.is_empty() {
                println!("No matching entries.");
            } else {
                for hit in &response.hits {
                    let title = hit.title.as_deref().unwrap_or("(untitled)");
                    println!(
                        "[{space}:{path}] ({kind}, {status}, score={score:.3}) {title}\n  {snippet}",
                        space = hit.space_id,
                        path = hit.path,
                        kind = hit.entry_type,
                        status = hit.status,
                        score = hit.score,
                        snippet = hit.snippet,
                    );
                }
                print_next_page(response.page.and_then(|page| page.next_offset));
            }
        }
        Command::Read { space, path } => {
            let entry = client.read_entry(&space, &path).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                println!(
                    "# {} ({}:{})",
                    entry.title.as_deref().unwrap_or(&entry.path),
                    entry.space_id,
                    entry.path
                );
                println!("type: {} | status: {}", entry.entry_type, entry.status);
                if let Some(attribution) = entry.attribution {
                    println!("attribution: {attribution}");
                }
                if !entry.sources.is_empty() {
                    println!("sources: {}", entry.sources.join(", "));
                }
                if !entry.outgoing_links.is_empty() {
                    println!("links: {}", entry.outgoing_links.join(", "));
                }
                if !entry.backlinks.is_empty() {
                    println!("backlinks: {}", entry.backlinks.join(", "));
                }
                println!("\n{}", entry.body.trim_end());
            }
        }
        Command::Remember {
            space,
            entry_type,
            title,
            body,
            attribution,
            sources,
            target_path,
            stale_after,
            due,
            assignee,
            extra,
        } => {
            let response = client
                .write_inbox(
                    &space,
                    &CliWriteInboxRequest {
                        entry_type,
                        title,
                        body,
                        attribution,
                        sources,
                        target_path,
                        stale_after,
                        due,
                        assignee,
                        extra: extra.into_iter().collect(),
                    },
                )
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if response.outcome == CliProposalOutcome::Duplicate {
                println!(
                    "Not saved: `{}` already holds this ({})",
                    response.duplicate_of.as_deref().unwrap_or("?"),
                    response.duplicate_reason.as_deref().unwrap_or("duplicate")
                );
            } else {
                println!(
                    "Queued in `{}` at `{}` (attribution={}, target=`{}`)",
                    response.space_id,
                    response.inbox_path.as_deref().unwrap_or("?"),
                    response.attribution,
                    response.target_path.as_deref().unwrap_or("?")
                );
                for path in &response.conflicts_with {
                    println!("  contradicts `{path}`");
                }
                if let Some(path) = &response.refines {
                    println!("  adds to `{path}` (consider `inbox merge`)");
                }
                if response.conflict_check_pending {
                    println!(
                        "  being compared with related entries; `inbox list` shows what is found"
                    );
                }
            }
        }
        Command::Ingest {
            space,
            path,
            source_kind,
            source_reference,
            format,
            owner_names,
            captured_at,
            force,
        } => {
            let from_stdin = path.as_deref().is_none_or(|path| path.as_os_str() == "-");
            let content = if from_stdin {
                let mut buffer = String::new();
                std::io::stdin()
                    .read_to_string(&mut buffer)
                    .map_err(|error| CliError::Config(format!("unable to read stdin: {error}")))?;
                buffer
            } else {
                let file = path.as_ref().expect("checked above");
                fs::read_to_string(file).map_err(|error| {
                    CliError::Config(format!("unable to read `{}`: {error}", file.display()))
                })?
            };
            let source_reference = source_reference.unwrap_or_else(|| match &path {
                Some(file) if !from_stdin => file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.display().to_string()),
                _ => "stdin".to_owned(),
            });
            let job = client
                .ingest(
                    &space,
                    &CliIngestRequest {
                        source_kind,
                        source_reference,
                        format,
                        content,
                        captured_at,
                        owner_names,
                        force,
                    },
                )
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&job)?);
            } else {
                println!(
                    "Queued as job {} ({} part(s)); follow it with `mnemosyne-cli ingest-job {}`.",
                    job.job_id, job.parts_total, job.job_id
                );
            }
        }
        Command::IngestJobs { space, page } => {
            let listing = client.ingest_jobs(space.as_ref(), page.into()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&listing)?);
            } else if listing.jobs.is_empty() {
                println!("No ingest jobs.");
            } else {
                for job in &listing.jobs {
                    println!(
                        "{} {} {} {}/{} {} [{}]",
                        job.created_at.format("%Y-%m-%d %H:%M"),
                        job.job_id,
                        job.state,
                        job.parts_done,
                        job.parts_total,
                        job.source_reference,
                        job.space_id
                    );
                }
                print_next_page(listing.page.and_then(|page| page.next_offset));
            }
        }
        Command::IngestJob { job_id } => {
            let job = client.ingest_job(&job_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&job)?);
            } else {
                print_ingest_job(&job);
            }
        }
        Command::CancelIngest { job_id } => {
            let job = client.cancel_ingest_job(&job_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&job)?);
            } else if job.cancel_requested && job.state == "running" {
                println!("Job {} stops after its current part.", job.job_id);
            } else {
                println!("Job {} is {}.", job.job_id, job.state);
            }
        }
        Command::Inbox { action } => match action {
            InboxCommand::List { space, page } => {
                let response = client.list_inbox(&space, page.into()).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else if response.items.is_empty() {
                    println!("Inbox for `{}` is empty.", response.space_id);
                } else {
                    for item in &response.items {
                        let title = item.title.as_deref().unwrap_or("(untitled)");
                        let attribution = item
                            .attribution
                            .map(|attr| attr.to_string())
                            .unwrap_or_else(|| "unspecified".to_owned());
                        println!(
                            "- `{}` ({}, {}): {}",
                            item.path, item.entry_type, attribution, title
                        );
                        for quote in &item.quotes {
                            println!("    > {quote}");
                        }
                        for path in &item.conflicts_with {
                            println!("    contradicts `{path}`");
                        }
                        if let Some(path) = &item.refines {
                            println!("    adds to `{path}`");
                        }
                        if item.conflict_check_pending {
                            println!("    still being compared with related entries");
                        }
                    }
                    print_next_page(response.page.and_then(|page| page.next_offset));
                }
            }
            InboxCommand::Accept {
                space,
                inbox_path,
                destination,
                title,
                body,
                entry_type,
                stale_after,
            } => {
                let response = client
                    .review_inbox(
                        &space,
                        &CliReviewInboxRequest {
                            inbox_path,
                            decision: CliReviewDecision::Accept,
                            destination_path: destination,
                            title,
                            body,
                            entry_type,
                            stale_after,
                            merge_into: None,
                        },
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    println!(
                        "Accepted `{}` -> `{}` (status={}, reviewed_by={})",
                        response.previous_path,
                        response.final_path,
                        response.status,
                        response.reviewed_by
                    );
                    for path in &response.updated_paths {
                        println!("  now contested: `{path}`");
                    }
                }
            }
            InboxCommand::Edit {
                space,
                inbox_path,
                destination,
                title,
                body,
                entry_type,
                stale_after,
            } => {
                let response = client
                    .review_inbox(
                        &space,
                        &CliReviewInboxRequest {
                            inbox_path,
                            decision: CliReviewDecision::Edit,
                            destination_path: destination,
                            title,
                            body,
                            entry_type,
                            stale_after,
                            merge_into: None,
                        },
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    println!("Edited `{}`", response.final_path);
                }
            }
            InboxCommand::Merge {
                space,
                inbox_path,
                merge_into,
                body,
            } => {
                let response = client
                    .review_inbox(
                        &space,
                        &CliReviewInboxRequest {
                            inbox_path,
                            decision: CliReviewDecision::Merge,
                            destination_path: None,
                            title: None,
                            body,
                            entry_type: None,
                            stale_after: None,
                            merge_into: Some(merge_into),
                        },
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    println!(
                        "Merged `{}` into `{}` (reviewed_by={})",
                        response.previous_path, response.final_path, response.reviewed_by
                    );
                }
            }
            InboxCommand::DraftMerge {
                space,
                inbox_path,
                merge_into,
            } => {
                let response = client
                    .draft_merge(
                        &space,
                        &CliMergeDraftRequest {
                            inbox_path,
                            merge_into,
                        },
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    print!("{}", response.body);
                    eprintln!("(drafted by {})", response.drafted_by);
                }
            }
            InboxCommand::Reject { space, inbox_path } => {
                let response = client
                    .review_inbox(
                        &space,
                        &CliReviewInboxRequest {
                            inbox_path,
                            decision: CliReviewDecision::Reject,
                            destination_path: None,
                            title: None,
                            body: None,
                            entry_type: None,
                            stale_after: None,
                            merge_into: None,
                        },
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    println!(
                        "Rejected `{}` -> `{}` (status={}, reviewed_by={})",
                        response.previous_path,
                        response.final_path,
                        response.status,
                        response.reviewed_by
                    );
                }
            }
        },
        Command::Commitments {
            spaces,
            include_inbox,
            include_archived,
            include_completed,
            page,
        } => {
            let filter = CliCommitmentsFilter {
                include_inbox,
                include_archived,
                include_completed,
                page: page.into(),
            };
            let response = client.list_commitments(&spaces, filter).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if response.commitments.is_empty() {
                println!("No commitments found.");
            } else {
                for commitment in &response.commitments {
                    let title = commitment.title.as_deref().unwrap_or("(untitled)");
                    let mut due_label = commitment
                        .due
                        .map(|date| format!("due {date}"))
                        .unwrap_or_else(|| "no due date".to_owned());
                    if let Some(completed) = commitment.completed {
                        due_label.push_str(&format!(", done {completed}"));
                    }
                    if let Some(assignee) = &commitment.assignee {
                        due_label.push_str(&format!(", for {assignee}"));
                    }
                    println!(
                        "[{space}:{path}] ({due_label}, {status}) {title}",
                        space = commitment.space_id,
                        path = commitment.path,
                        status = commitment.status,
                    );
                }
                print_next_page(response.page.and_then(|page| page.next_offset));
            }
        }
        Command::Complete {
            space,
            path,
            completed_on,
            reopen,
        } => {
            let response = client
                .complete_commitment(
                    &space,
                    &CliCompleteCommitmentRequest {
                        path,
                        completed_on,
                        reopen,
                    },
                )
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                match response.completed {
                    Some(date) => println!(
                        "Completed [{}:{}] on {date}",
                        response.space_id, response.path
                    ),
                    None => println!("Reopened [{}:{}]", response.space_id, response.path),
                }
            }
        }
        Command::Admin { action } => match action {
            AdminCommand::Show => {
                let overview = client.admin_overview().await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&overview)?);
                } else {
                    print_admin_overview(&overview);
                }
            }
            AdminCommand::Apply { action } => {
                let text = if action == "-" {
                    let mut buffer = String::new();
                    std::io::stdin()
                        .read_to_string(&mut buffer)
                        .map_err(|error| {
                            CliError::Config(format!("unable to read stdin: {error}"))
                        })?;
                    buffer
                } else {
                    action
                };
                let action: serde_json::Value = serde_json::from_str(&text)?;
                let outcome = client.administer(&action).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else {
                    println!("{}", outcome["summary"].as_str().unwrap_or("done"));
                    if let Some(revision) = outcome["revision"].as_i64() {
                        println!("configuration revision {revision}");
                    }
                    if let Some(token) =
                        outcome.get("issued_token").filter(|token| !token.is_null())
                    {
                        println!(
                            "token `{}` secret (shown once): {}",
                            token["token_id"].as_str().unwrap_or_default(),
                            token["secret"].as_str().unwrap_or_default()
                        );
                    }
                }
            }
            AdminCommand::Models { provider } => {
                let listing = client.provider_models(&provider).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&listing)?);
                } else {
                    for model in listing["models"].as_array().into_iter().flatten() {
                        println!("{}", model.as_str().unwrap_or_default());
                    }
                }
            }
            AdminCommand::History { page } => {
                let history = client.admin_history(page.into()).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&history)?);
                } else {
                    for revision in history["revisions"].as_array().into_iter().flatten() {
                        println!(
                            "#{} {} by {}: {}",
                            revision["revision"],
                            text_of(&revision["created_at"]),
                            text_of(&revision["created_by"]),
                            text_of(&revision["summary"])
                        );
                    }
                    print_next_page(
                        history["page"]["next_offset"]
                            .as_u64()
                            .map(|next| next as usize),
                    );
                }
            }
            AdminCommand::Audit {
                page,
                denied,
                space,
            } => {
                let audit = client
                    .admin_audit(page.into(), denied.then_some("denied"), space.as_ref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&audit)?);
                } else {
                    for event in audit["events"].as_array().into_iter().flatten() {
                        println!(
                            "{} {} {} {} {}{}",
                            text_of(&event["occurred_at"]),
                            text_of(&event["outcome"]),
                            text_of(&event["principal_id"]),
                            text_of(&event["operation"]),
                            text_of(&event["space_id"]),
                            event["reason"]
                                .as_str()
                                .map(|reason| format!(" ({reason})"))
                                .unwrap_or_default()
                        );
                    }
                    print_next_page(
                        audit["page"]["next_offset"]
                            .as_u64()
                            .map(|next| next as usize),
                    );
                }
            }
        },
        Command::Link => {
            let link = client.create_link_code().await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&link)?);
            } else {
                println!("Link code: {}", link.code);
                println!(
                    "Valid until {}. Send the bot: /link {}",
                    link.expires_at.format("%Y-%m-%d %H:%M UTC"),
                    link.code
                );
            }
        }
        Command::Whoami => {
            let session = client.session().await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!(
                    "{} ({}, {}) via token `{}`",
                    session.principal.display_name,
                    session.principal.principal_id,
                    session.principal.kind,
                    session.token_id
                );
                if session.spaces.is_empty() {
                    println!("No spaces.");
                }
                for space in &session.spaces {
                    println!(
                        "  {} ({}): {}",
                        space.space_id,
                        space.role,
                        space.operations.join(", ")
                    );
                }
                if !session.personal_operations.is_empty() {
                    println!("  personal: {}", session.personal_operations.join(", "));
                }
            }
        }
        Command::Graph {
            spaces,
            include_inbox,
            include_archived,
        } => {
            let graph = client
                .graph(&spaces, include_inbox, include_archived)
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&graph)?);
            } else {
                let nodes = graph["nodes"].as_array().map_or(0, Vec::len);
                let edges = graph["edges"].as_array().into_iter().flatten();
                let edges: Vec<&serde_json::Value> = edges.collect();
                println!("{nodes} nodes, {} links", edges.len());
                for edge in edges {
                    println!(
                        "{} {} {}",
                        text_of(&edge["source"]),
                        if edge["kind"] == "merged_into" {
                            "=merged=>"
                        } else {
                            "->"
                        },
                        text_of(&edge["target"])
                    );
                }
                if graph["truncated"] == true {
                    println!("(truncated: too many entries; pick spaces with --space)");
                }
            }
        }
        Command::Remind {
            message,
            wait,
            at,
            cron,
            timezone,
            link,
            channels,
        } => {
            let mut request = serde_json::json!({ "message": message });
            for (key, value) in [
                ("in", wait),
                ("at", at),
                ("cron", cron),
                ("timezone", timezone),
                ("link", link),
            ] {
                if let Some(value) = value {
                    request[key] = serde_json::Value::String(value);
                }
            }
            if !channels.is_empty() {
                request["channels"] = serde_json::json!(channels);
            }
            let view = client.set_reminder(&request).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!(
                    "Reminder {} set: {} ({}), next {}",
                    text_of(&view["reminder_id"]),
                    text_of(&view["message"]),
                    text_of(&view["repeat"]),
                    text_of(&view["next_fire_at"])
                );
            }
        }
        Command::Upcoming { page } => {
            let listing = client.upcoming_reminders(page.into()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&listing)?);
            } else {
                let reminders = listing["reminders"].as_array().cloned().unwrap_or_default();
                if reminders.is_empty() {
                    println!("Nothing to come.");
                }
                for reminder in &reminders {
                    println!(
                        "{} {} ({}) {}{}",
                        text_of(&reminder["next_fire_at"]),
                        reminder["reminder_id"].as_str().unwrap_or("schedule"),
                        text_of(&reminder["repeat"]),
                        text_of(&reminder["title"]),
                        reminder["link"]
                            .as_str()
                            .map(|link| format!(" [{link}]"))
                            .unwrap_or_default()
                    );
                }
                print_next_page(
                    listing["page"]["next_offset"]
                        .as_u64()
                        .map(|next| next as usize),
                );
            }
        }
        Command::CancelReminder { reminder_id } => {
            let view = client.cancel_reminder(&reminder_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("Cancelled: {}", text_of(&view["message"]));
            }
        }
        Command::Snooze { event_id, wait } => {
            let view = client.snooze_reminder(&event_id, wait.as_deref()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("Snoozed until {}", text_of(&view["next_fire_at"]));
            }
        }
        Command::Done { event_id } => {
            let reply = client.reminder_done(&event_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&reply)?);
            } else {
                println!("Done.");
            }
        }
        Command::Reminders { page } => {
            let response = client.list_reminders(page.into()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if response.reminders.is_empty() {
                println!("No reminders yet.");
            } else {
                for reminder in &response.reminders {
                    let deliveries = reminder
                        .deliveries
                        .iter()
                        .map(|status| format!("{}: {}", status.channel, status.state))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let place = match (&reminder.space_id, &reminder.entry_path) {
                        (Some(space), Some(path)) => format!(" [{space}/{path}]"),
                        _ => String::new(),
                    };
                    let due = reminder
                        .due
                        .map(|due| format!(" (due {due})"))
                        .unwrap_or_default();
                    println!(
                        "{created} {id} {kind}{place}{due} {title}{deliveries}{done}",
                        created = reminder.created_at.format("%Y-%m-%d %H:%M"),
                        id = reminder.event_id,
                        kind = reminder.kind,
                        title = reminder.title,
                        deliveries = if deliveries.is_empty() {
                            String::new()
                        } else {
                            format!(" — {deliveries}")
                        },
                        done = if reminder.done_at.is_some() {
                            " (done)"
                        } else {
                            ""
                        },
                    );
                }
                print_next_page(response.page.and_then(|page| page.next_offset));
            }
        }
        Command::Notify { action } => {
            let view = match action {
                NotifyCommand::Show => client.notification_preferences().await?,
                NotifyCommand::Set {
                    enable,
                    disable,
                    channels,
                    no_channels,
                    lead_days,
                    remind_on_due_date,
                    overdue_every,
                    overdue_horizon,
                    deliver_at,
                    timezone,
                    spaces,
                    all_spaces,
                } => {
                    let update = CliNotificationPreferenceUpdate {
                        enabled: if enable {
                            Some(true)
                        } else if disable {
                            Some(false)
                        } else {
                            None
                        },
                        channels: if no_channels {
                            Some(Vec::new())
                        } else {
                            (!channels.is_empty()).then_some(channels)
                        },
                        lead_days,
                        remind_on_due_date,
                        overdue_repeat_days: overdue_every,
                        overdue_horizon_days: overdue_horizon,
                        deliver_at,
                        timezone,
                        spaces: if all_spaces {
                            Some(Vec::new())
                        } else {
                            (!spaces.is_empty()).then_some(spaces)
                        },
                    };
                    client.update_notification_preferences(&update).await?
                }
            };
            if output_json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                print_notification_preferences(&view);
            }
        }
    }

    Ok(())
}

/// Parses `--extra KEY=VALUE`: VALUE as JSON when it parses, else as text.
fn parse_extra_field(text: &str) -> Result<(String, serde_json::Value), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("expected KEY=VALUE, got `{text}`"))?;
    let key = key.trim();
    if key.is_empty() {
        return Err("the field name is empty".to_owned());
    }
    let value = serde_json::from_str(value).unwrap_or_else(|_| serde_json::Value::from(value));
    Ok((key.to_owned(), value))
}

fn text_of(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => "-".to_owned(),
        other => other.to_string(),
    }
}

fn print_admin_overview(overview: &serde_json::Value) {
    let empty = Vec::new();
    let list = |value: &serde_json::Value| value.as_array().unwrap_or(&empty).clone();
    let settings = &overview["settings"];
    println!(
        "Configuration revision {} ({} by {})",
        overview["revision"]["revision"],
        text_of(&overview["revision"]["created_at"]),
        text_of(&overview["revision"]["created_by"])
    );
    for problem in list(&overview["problems"]) {
        println!("  problem: {}", text_of(&problem));
    }

    println!("\nSpaces:");
    for space in list(&settings["spaces"]) {
        let members: Vec<String> = list(&overview["memberships"])
            .iter()
            .filter(|membership| membership["space_id"] == space["id"])
            .map(|membership| {
                format!(
                    "{} ({})",
                    text_of(&membership["principal_id"]),
                    text_of(&membership["role"])
                )
            })
            .collect();
        println!(
            "  {} at {}{}: {}",
            text_of(&space["id"]),
            text_of(&space["path"]),
            if space["private"] == true {
                ", private"
            } else {
                ""
            },
            if members.is_empty() {
                "no members".to_owned()
            } else {
                members.join(", ")
            }
        );
    }

    println!("\nPrincipals:");
    for principal in list(&overview["principals"]) {
        println!(
            "  {} \"{}\" {}{}",
            text_of(&principal["principal_id"]),
            text_of(&principal["display_name"]),
            text_of(&principal["kind"]),
            if principal["admin"] == true {
                ", admin"
            } else {
                ""
            }
        );
    }

    println!("\nTokens:");
    for token in list(&overview["tokens"]) {
        let scope = if token["all_spaces"] == true {
            "all spaces".to_owned()
        } else {
            list(&token["allowed_spaces"])
                .iter()
                .map(text_of)
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "  {} for {} [{}] {}{}",
            text_of(&token["token_id"]),
            text_of(&token["principal_id"]),
            scope,
            list(&token["allowed_operations"])
                .iter()
                .map(text_of)
                .collect::<Vec<_>>()
                .join(", "),
            if token["revoked_at"].is_null() {
                ""
            } else {
                " (revoked)"
            }
        );
    }

    println!("\nModels:");
    let stored = list(&overview["stored_secrets"]);
    if let Some(providers) = settings["llm"]["providers"].as_object() {
        for (name, provider) in providers {
            let has_key = stored.contains(&serde_json::Value::String(format!(
                "provider:{name}:api_key"
            )));
            println!(
                "  provider {name}: {}{}{}",
                text_of(&provider["kind"]),
                provider["base_url"]
                    .as_str()
                    .map(|url| format!(" at {url}"))
                    .unwrap_or_default(),
                if has_key { ", API key stored" } else { "" }
            );
        }
    }
    if let Some(tasks) = settings["llm"]["tasks"].as_object() {
        for (task, route) in tasks {
            if !route.is_null() {
                println!(
                    "  {task} -> {} / {}",
                    text_of(&route["provider"]),
                    text_of(&route["model"])
                );
            }
        }
    }

    let reminders = &settings["reminders"];
    println!(
        "\nReminders: every {} s, up to {} attempts, give up after {} h",
        reminders["tick_seconds"], reminders["max_attempts"], reminders["max_delivery_age_hours"]
    );
    for channel in list(&reminders["channels"]) {
        println!(
            "  channel {}: {}{}",
            text_of(&channel["name"]),
            text_of(&channel["kind"]),
            channel["url"]
                .as_str()
                .map(|url| format!(" to {url}"))
                .unwrap_or_default()
        );
    }
    println!(
        "\nGit commits as {} <{}>",
        text_of(&settings["committer_name"]),
        text_of(&settings["committer_email"])
    );
}

fn print_notification_preferences(view: &CliNotificationPreferenceView) {
    let preference = &view.preference;
    let list_or = |items: Vec<String>, empty: &str| {
        if items.is_empty() {
            empty.to_owned()
        } else {
            items.join(", ")
        }
    };
    println!(
        "Reminders {} (from {})",
        if preference.enabled { "on" } else { "off" },
        view.source
    );
    println!(
        "  lead days: {}",
        list_or(
            preference.lead_days.iter().map(u32::to_string).collect(),
            "none"
        )
    );
    println!("  on the due date: {}", preference.remind_on_due_date);
    println!(
        "  overdue: every {} day(s), for {} day(s)",
        preference.overdue_repeat_days, preference.overdue_horizon_days
    );
    println!("  at {} {}", preference.deliver_at, preference.timezone);
    println!(
        "  channels: {}",
        list_or(preference.channels.clone(), "none (listed only)")
    );
    println!(
        "  spaces: {}",
        list_or(
            preference.spaces.iter().map(ToString::to_string).collect(),
            "all readable"
        )
    );
    println!(
        "  available channels: {}",
        list_or(view.available_channels.clone(), "none")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_subcommands_parse_cleanly() {
        let search = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--url",
            "http://127.0.0.1:9090",
            "--token",
            "mem_test_token_12345",
            "--json",
            "search",
            "quarterly report",
            "--space",
            "private",
            "--type",
            "commitment",
            "--limit",
            "5",
        ])
        .unwrap();
        assert!(search.json);
        assert!(matches!(search.command, Command::Search { .. }));

        let remember = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token-file",
            "/run/secrets/mnemosyne-token",
            "remember",
            "--space",
            "private",
            "--type",
            "commitment",
            "--title",
            "Send tax forms",
            "--body",
            "Upload PDFs for [[people/accountant]].",
            "--attribution",
            "stated-by-owner",
            "--due",
            "2027-04-10",
        ])
        .unwrap();
        assert!(matches!(remember.command, Command::Remember { .. }));

        let review = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token",
            "mem_test_token_12345",
            "inbox",
            "accept",
            "private",
            "inbox/send-tax-forms.md",
            "--destination",
            "commitments/tax-2027.md",
        ])
        .unwrap();
        assert!(matches!(
            review.command,
            Command::Inbox {
                action: InboxCommand::Accept { .. }
            }
        ));

        let ingest = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token",
            "mem_test_token_12345",
            "ingest",
            "--space",
            "private",
            "--format",
            "chat-json",
            "--owner",
            "Khachatur",
            "export.json",
        ])
        .unwrap();
        assert!(matches!(
            ingest.command,
            Command::Ingest {
                format: CliSourceFormat::ChatJson,
                ..
            }
        ));

        let merge = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token",
            "mem_test_token_12345",
            "inbox",
            "merge",
            "private",
            "inbox/standup.md",
            "--into",
            "decisions/standup.md",
        ])
        .unwrap();
        assert!(matches!(
            merge.command,
            Command::Inbox {
                action: InboxCommand::Merge { .. }
            }
        ));

        let draft = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "inbox",
            "draft-merge",
            "private",
            "inbox/standup.md",
            "--into",
            "decisions/standup.md",
        ])
        .unwrap();
        assert!(matches!(
            draft.command,
            Command::Inbox {
                action: InboxCommand::DraftMerge { .. }
            }
        ));
    }

    #[test]
    fn commitment_and_reminder_commands_parse() {
        let complete = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "complete",
            "private",
            "commitments/taxes.md",
            "--on",
            "2027-03-09",
        ])
        .unwrap();
        assert!(matches!(
            complete.command,
            Command::Complete {
                completed_on: Some(_),
                reopen: false,
                ..
            }
        ));
        assert!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "complete",
                "private",
                "commitments/taxes.md",
                "--on",
                "2027-03-09",
                "--reopen",
            ])
            .is_err()
        );

        let set = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "notify",
            "set",
            "--lead-days",
            "7,1",
            "--at",
            "08:30",
            "--timezone",
            "Asia/Yerevan",
            "--channel",
            "phone",
            "--disable",
        ])
        .unwrap();
        let Command::Notify {
            action:
                NotifyCommand::Set {
                    lead_days,
                    disable,
                    channels,
                    ..
                },
        } = set.command
        else {
            panic!("expected notify set");
        };
        assert_eq!(lead_days, Some(vec![7, 1]));
        assert!(disable);
        assert_eq!(channels, ["phone"]);
        assert!(
            CliArgs::try_parse_from(["mnemosyne-cli", "notify", "set", "--enable", "--disable"])
                .is_err()
        );

        let reminders = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "reminders",
            "--limit",
            "5",
            "--offset",
            "10",
        ])
        .unwrap();
        assert!(matches!(
            reminders.command,
            Command::Reminders {
                page: PageArgs {
                    limit: Some(5),
                    offset: Some(10)
                }
            }
        ));

        let whoami = CliArgs::try_parse_from(["mnemosyne-cli", "whoami"]).unwrap();
        assert!(matches!(whoami.command, Command::Whoami));

        let apply = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "admin",
            "apply",
            r#"{"action":"remove_space","space_id":"old"}"#,
        ])
        .unwrap();
        assert!(matches!(
            apply.command,
            Command::Admin {
                action: AdminCommand::Apply { .. }
            }
        ));
        let audit =
            CliArgs::try_parse_from(["mnemosyne-cli", "admin", "audit", "--denied"]).unwrap();
        assert!(matches!(
            audit.command,
            Command::Admin {
                action: AdminCommand::Audit { denied: true, .. }
            }
        ));
    }

    #[test]
    fn rare_options_reach_every_request_field() {
        let remember = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "remember",
            "--space",
            "family",
            "--type",
            "commitment",
            "--title",
            "Book flights",
            "--body",
            "For March.",
            "--assignee",
            "anna",
            "--extra",
            "priority=2",
            "--extra",
            "context=trip planning",
        ])
        .unwrap();
        let Command::Remember {
            assignee, extra, ..
        } = remember.command
        else {
            panic!("remember");
        };
        assert_eq!(assignee.as_deref(), Some("anna"));
        assert_eq!(
            extra,
            [
                ("priority".to_owned(), serde_json::json!(2)),
                ("context".to_owned(), serde_json::json!("trip planning")),
            ]
        );
        assert!(parse_extra_field("no-equals-sign").is_err());
        assert!(parse_extra_field("=value").is_err());

        let search =
            CliArgs::try_parse_from(["mnemosyne-cli", "search", "tax", "--as-of", "2027-01-01"])
                .unwrap();
        assert!(matches!(
            search.command,
            Command::Search {
                as_of_date: Some(_),
                ..
            }
        ));

        let ingest = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "ingest",
            "--space",
            "private",
            "--captured-at",
            "2026-12-01T09:00:00Z",
            "notes.txt",
        ])
        .unwrap();
        assert!(matches!(
            ingest.command,
            Command::Ingest {
                captured_at: Some(_),
                ..
            }
        ));

        let audit =
            CliArgs::try_parse_from(["mnemosyne-cli", "admin", "audit", "--space", "family"])
                .unwrap();
        assert!(matches!(
            audit.command,
            Command::Admin {
                action: AdminCommand::Audit { space: Some(_), .. }
            }
        ));
    }
}
