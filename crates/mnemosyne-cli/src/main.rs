use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliConverseTurn, CliError, CliFile,
    CliIngestJob, CliIngestRequest, CliMergeDraftRequest, CliNotificationPreferenceUpdate,
    CliNotificationPreferenceView, CliPage, CliProposalOutcome, CliReviewDecision,
    CliReviewInboxRequest, CliSearchRequest, CliSourceFormat, CliUpdateEntryResponse,
    CliWriteInboxRequest, MnemosyneRestClient,
};
use mnemosyne_core::ClaimAttribution;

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
/// A file to send: its name and bytes; the server works out the rest.
fn file_at(path: &std::path::Path) -> Result<CliFile, CliError> {
    let bytes = fs::read(path).map_err(|error| {
        CliError::Config(format!("unable to read `{}`: {error}", path.display()))
    })?;
    Ok(CliFile {
        file_name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned()),
        media_type: None,
        bytes,
    })
}

fn print_ingest_job(job: &CliIngestJob) {
    println!(
        "Job {}: {} ({}/{} parts)",
        job.job_id, job.state, job.parts_done, job.parts_total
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
    /// Search reviewed knowledge entries in the vault.
    Search {
        /// Free-text search query.
        query: String,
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
    Read { path: String },

    /// Talk with the assistant: one question, or with none a conversation
    /// read line by line from the terminal (an empty line or Ctrl-D ends it).
    Chat { message: Vec<String> },

    /// Change an entry: any field or its status. Fields not given stay;
    /// `--clear-*` removes an optional one. Not for inbox proposals (review them).
    Edit {
        path: String,
        #[command(flatten)]
        changes: EntryChanges,
    },

    /// Rename or move an entry; every link to it follows, and its reminders.
    Mv { path: String, new_path: String },

    /// Delete an entry (git history keeps it); lists links that now lead nowhere.
    Rm { path: String },

    /// Propose a new memory entry into the review inbox.
    Remember {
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
        /// Another frontmatter field, `KEY=VALUE` (VALUE is JSON or text; repeatable).
        #[arg(long = "extra", value_parser = parse_extra_field)]
        extra: Vec<(String, serde_json::Value)>,
    },

    /// Queue a file (or stdin) for extraction into the inbox; returns at once.
    Ingest {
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

    /// Send any file for the server to read and queue for extraction: text,
    /// Markdown, chat JSON, PDF, DOCX, or audio (transcribed first).
    IngestFile {
        path: PathBuf,
        /// Kind of source recorded as provenance.
        #[arg(long, default_value = "cli")]
        source_kind: String,
        /// Locator recorded as provenance (default: the file name).
        #[arg(long)]
        source_reference: Option<String>,
        /// Extract again even if this exact content was ingested before.
        #[arg(long)]
        force: bool,
    },

    /// Print what is said in an audio file (nothing is stored).
    Transcribe { path: PathBuf },

    /// List or review pending inbox proposals.
    Inbox {
        #[command(subcommand)]
        action: InboxCommand,
    },

    /// List commitment entries.
    Commitments {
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
        path: String,
        /// Date it was done (default: today).
        #[arg(long = "on")]
        completed_on: Option<NaiveDate>,
        #[arg(long, conflicts_with = "completed_on")]
        reopen: bool,
    },

    /// The knowledge graph: entries and the wikilinks between them.
    Graph {
        #[arg(long)]
        include_inbox: bool,
        #[arg(long)]
        include_archived: bool,
    },

    /// Your ingest jobs, newest first.
    IngestJobs {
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
        /// An entry it is about: its path, such as `people/sam`.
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

    /// Check that the token works and show what the server offers.
    Whoami,

    /// Server configuration.
    Admin {
        #[command(subcommand)]
        action: AdminCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
    /// Show owner names, models, entry types and reminder channels.
    Show,
    /// Make one change, given as JSON such as
    /// `{"action": "set_owner_names", "names": ["Sam"]}`; `-` reads stdin.
    Apply { action: String },
    /// The models a provider offers, to pick one for `route_task`.
    Models { provider: String },
    /// Configuration revisions, newest first.
    History {
        #[command(flatten)]
        page: PageArgs,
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
    },
}

#[derive(Debug, Subcommand)]
enum InboxCommand {
    /// List pending inbox items.
    List {
        #[command(flatten)]
        page: PageArgs,
    },
    /// Promote an inbox item to `active` (optionally editing fields or destination path).
    Accept {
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
        inbox_path: String,
        /// Existing entry to merge into.
        #[arg(long = "into")]
        merge_into: String,
        /// Full merged body (default: append the item's body).
        #[arg(long)]
        body: Option<String>,
    },
    /// Have the chat model combine an inbox item with an existing
    /// entry and print the draft; nothing changes. Pass it to `merge --body`.
    DraftMerge {
        inbox_path: String,
        /// Existing entry to merge into.
        #[arg(long = "into")]
        merge_into: String,
    },
    /// Reject an inbox item, moving it to `archive/`.
    Reject { inbox_path: String },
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
            entry_types,
            include_inbox,
            include_archived,
            as_of_date,
            page,
        } => {
            let response = client
                .search(&CliSearchRequest {
                    query,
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
                        "[{path}] ({kind}, {status}, score={score:.3}) {title}\n  {snippet}",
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
        Command::Chat { message } => {
            let mut turns = Vec::new();
            let one_question = !message.is_empty();
            let mut pending = (!message.is_empty()).then(|| message.join(" "));
            loop {
                let text = match pending.take() {
                    Some(text) => text,
                    None if one_question => break,
                    None => {
                        eprint!("> ");
                        let mut line = String::new();
                        if std::io::stdin().read_line(&mut line).map_err(|error| {
                            CliError::Config(format!("cannot read the terminal: {error}"))
                        })? == 0
                            || line.trim().is_empty()
                        {
                            break;
                        }
                        line.trim().to_owned()
                    }
                };
                turns.push(CliConverseTurn::owner(text));
                let answer = client.converse(&turns).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&answer)?);
                } else {
                    println!("{}", answer.reply);
                    if !answer.actions.is_empty() {
                        let used: Vec<String> = answer
                            .actions
                            .iter()
                            .map(|action| {
                                if action.ok {
                                    action.tool.clone()
                                } else {
                                    format!("{} (failed)", action.tool)
                                }
                            })
                            .collect();
                        eprintln!("[used: {}]", used.join(", "));
                    }
                }
                turns.push(CliConverseTurn::assistant(answer.reply));
                if turns.len() > 60 {
                    turns.drain(..2);
                }
            }
        }
        Command::Edit { path, changes } => {
            let changes = changes
                .into_request()
                .map_err(|error| CliError::Config(format!("cannot read the new body: {error}")))?;
            let update = client.update_entry(&path, &changes).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&update)?);
            } else {
                print_update(&update);
            }
        }
        Command::Mv { path, new_path } => {
            let update = client
                .update_entry(&path, &serde_json::json!({ "path": new_path }))
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&update)?);
            } else {
                print_update(&update);
            }
        }
        Command::Rm { path } => {
            let deleted = client.delete_entry(&path).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&deleted)?);
            } else {
                println!("Deleted `{}`", deleted.path);
                if !deleted.dangling_links_from.is_empty() {
                    println!(
                        "Links to it now lead nowhere in: {}",
                        deleted.dangling_links_from.join(", ")
                    );
                }
            }
        }
        Command::Read { path } => {
            let entry = client.read_entry(&path).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                println!(
                    "# {} ({})",
                    entry.title.as_deref().unwrap_or(&entry.path),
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
            entry_type,
            title,
            body,
            attribution,
            sources,
            target_path,
            stale_after,
            due,
            extra,
        } => {
            let response = client
                .write_inbox(&CliWriteInboxRequest {
                    entry_type,
                    title,
                    body,
                    attribution,
                    sources,
                    target_path,
                    stale_after,
                    due,
                    extra: extra.into_iter().collect(),
                })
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
                    "Queued at `{}` (attribution={}, target=`{}`)",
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
                .ingest(&CliIngestRequest {
                    source_kind,
                    source_reference,
                    format,
                    content,
                    captured_at,
                    owner_names,
                    force,
                })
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
        Command::IngestFile {
            path,
            source_kind,
            source_reference,
            force,
        } => {
            let response = client
                .ingest_file(
                    file_at(&path)?,
                    Some(&source_kind),
                    source_reference.as_deref(),
                    force,
                )
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                if let Some(transcript) = &response.transcript {
                    println!("Transcript:\n{transcript}\n");
                }
                println!(
                    "Read `{}` as {}; queued as job {}; follow it with `mnemosyne-cli ingest-job {}`.",
                    response.file_name, response.read_as, response.job.job_id, response.job.job_id
                );
            }
        }
        Command::Transcribe { path } => {
            let transcript = client.transcribe(file_at(&path)?).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&transcript)?);
            } else {
                println!("{}", transcript.text);
            }
        }
        Command::IngestJobs { page } => {
            let listing = client.ingest_jobs(page.into()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&listing)?);
            } else if listing.jobs.is_empty() {
                println!("No ingest jobs.");
            } else {
                for job in &listing.jobs {
                    println!(
                        "{} {} {} {}/{} {}",
                        job.created_at.format("%Y-%m-%d %H:%M"),
                        job.job_id,
                        job.state,
                        job.parts_done,
                        job.parts_total,
                        job.source_reference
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
            InboxCommand::List { page } => {
                let response = client.list_inbox(page.into()).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else if response.items.is_empty() {
                    println!("The inbox is empty.");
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
                inbox_path,
                destination,
                title,
                body,
                entry_type,
                stale_after,
            } => {
                let response = client
                    .review_inbox(&CliReviewInboxRequest {
                        inbox_path,
                        decision: CliReviewDecision::Accept,
                        destination_path: destination,
                        title,
                        body,
                        entry_type,
                        stale_after,
                        merge_into: None,
                    })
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
                inbox_path,
                destination,
                title,
                body,
                entry_type,
                stale_after,
            } => {
                let response = client
                    .review_inbox(&CliReviewInboxRequest {
                        inbox_path,
                        decision: CliReviewDecision::Edit,
                        destination_path: destination,
                        title,
                        body,
                        entry_type,
                        stale_after,
                        merge_into: None,
                    })
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    println!("Edited `{}`", response.final_path);
                }
            }
            InboxCommand::Merge {
                inbox_path,
                merge_into,
                body,
            } => {
                let response = client
                    .review_inbox(&CliReviewInboxRequest {
                        inbox_path,
                        decision: CliReviewDecision::Merge,
                        destination_path: None,
                        title: None,
                        body,
                        entry_type: None,
                        stale_after: None,
                        merge_into: Some(merge_into),
                    })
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
                inbox_path,
                merge_into,
            } => {
                let response = client
                    .draft_merge(&CliMergeDraftRequest {
                        inbox_path,
                        merge_into,
                    })
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&response)?);
                } else {
                    print!("{}", response.body);
                    eprintln!("(drafted by {})", response.drafted_by);
                }
            }
            InboxCommand::Reject { inbox_path } => {
                let response = client
                    .review_inbox(&CliReviewInboxRequest {
                        inbox_path,
                        decision: CliReviewDecision::Reject,
                        destination_path: None,
                        title: None,
                        body: None,
                        entry_type: None,
                        stale_after: None,
                        merge_into: None,
                    })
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
            let response = client.list_commitments(filter).await?;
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
                    println!(
                        "[{path}] ({due_label}, {status}) {title}",
                        path = commitment.path,
                        status = commitment.status,
                    );
                }
                print_next_page(response.page.and_then(|page| page.next_offset));
            }
        }
        Command::Complete {
            path,
            completed_on,
            reopen,
        } => {
            let response = client
                .complete_commitment(&CliCompleteCommitmentRequest {
                    path,
                    completed_on,
                    reopen,
                })
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                match response.completed {
                    Some(date) => println!("Completed [{}] on {date}", response.path),
                    None => println!("Reopened [{}]", response.path),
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
        },
        Command::Whoami => {
            let session = client.session().await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!("The token works.");
                println!(
                    "Reminders: {}",
                    if session.reminders_available {
                        "available"
                    } else {
                        "not available"
                    }
                );
                print_entry_types(&session.entry_types);
            }
        }
        Command::Graph {
            include_inbox,
            include_archived,
        } => {
            let graph = client.graph(include_inbox, include_archived).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&graph)?);
            } else {
                let nodes = graph["nodes"].as_array().map_or(0, Vec::len);
                let edges = graph["edges"].as_array().into_iter().flatten();
                let edges: Vec<&serde_json::Value> = edges.collect();
                println!("{nodes} nodes, {} links", edges.len());
                for edge in edges {
                    println!(
                        "{} -> {}",
                        text_of(&edge["source"]),
                        text_of(&edge["target"])
                    );
                }
                if graph["truncated"] == true {
                    println!("(truncated: too many entries)");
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
                    let place = reminder
                        .entry_path
                        .as_ref()
                        .map(|path| format!(" [{path}]"))
                        .unwrap_or_default();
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

/// The fields `edit` can change.
#[derive(Debug, clap::Args)]
struct EntryChanges {
    #[arg(long, conflicts_with = "clear_title")]
    title: Option<String>,
    #[arg(long)]
    clear_title: bool,
    #[arg(long = "type")]
    entry_type: Option<String>,
    /// The whole new body; `-` reads it from stdin.
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// Read the new body from a file.
    #[arg(long)]
    body_file: Option<std::path::PathBuf>,
    #[arg(long, value_parser = ["active", "contested", "stale", "archived"])]
    status: Option<String>,
    #[arg(long, conflicts_with = "clear_stale_after")]
    stale_after: Option<NaiveDate>,
    #[arg(long)]
    clear_stale_after: bool,
    #[arg(long, conflicts_with = "clear_due")]
    due: Option<NaiveDate>,
    #[arg(long)]
    clear_due: bool,
    /// A cron line, such as `0 9 * * SAT`.
    #[arg(long, conflicts_with = "clear_remind")]
    remind: Option<String>,
    #[arg(long)]
    clear_remind: bool,
    #[arg(long, conflicts_with = "clear_remind_until")]
    remind_until: Option<NaiveDate>,
    #[arg(long)]
    clear_remind_until: bool,
    #[arg(long, value_parser = ["stated-by-owner", "stated-by-other", "ai-inferred"], conflicts_with = "clear_attribution")]
    attribution: Option<String>,
    #[arg(long)]
    clear_attribution: bool,
    #[arg(long, conflicts_with = "clear_author")]
    author: Option<String>,
    #[arg(long)]
    clear_author: bool,
    /// Replaces the sources (repeatable).
    #[arg(long = "source")]
    sources: Vec<String>,
    /// Set a field of your own, `KEY=VALUE` (VALUE is JSON or text; repeatable).
    #[arg(long = "extra", value_parser = parse_extra_field)]
    extra: Vec<(String, serde_json::Value)>,
    /// Remove a field of your own (repeatable).
    #[arg(long = "unset")]
    unset: Vec<String>,
}

impl EntryChanges {
    /// The request body: only what was asked for.
    fn into_request(self) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        use serde_json::{Value, json};
        let mut request = serde_json::Map::new();
        let mut put = |key: &str, value: Option<Value>, clear: bool| {
            if let Some(value) = value {
                request.insert(key.to_owned(), value);
            } else if clear {
                request.insert(key.to_owned(), Value::Null);
            }
        };
        put("title", self.title.map(Value::from), self.clear_title);
        put("entry_type", self.entry_type.map(Value::from), false);
        let body = match (self.body, self.body_file) {
            (Some(body), _) if body == "-" => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
                Some(text)
            }
            (Some(body), _) => Some(body),
            (None, Some(file)) => Some(std::fs::read_to_string(file)?),
            (None, None) => None,
        };
        put("body", body.map(Value::from), false);
        put("status", self.status.map(Value::from), false);
        put(
            "stale_after",
            self.stale_after.map(|date| json!(date)),
            self.clear_stale_after,
        );
        put("due", self.due.map(|date| json!(date)), self.clear_due);
        put("remind", self.remind.map(Value::from), self.clear_remind);
        put(
            "remind_until",
            self.remind_until.map(|date| json!(date)),
            self.clear_remind_until,
        );
        put(
            "attribution",
            self.attribution.map(Value::from),
            self.clear_attribution,
        );
        put("author", self.author.map(Value::from), self.clear_author);
        if !self.sources.is_empty() {
            put("sources", Some(json!(self.sources)), false);
        }
        let mut extra = serde_json::Map::new();
        for (key, value) in self.extra {
            extra.insert(key, value);
        }
        for key in self.unset {
            extra.insert(key, Value::Null);
        }
        if !extra.is_empty() {
            put("extra", Some(Value::Object(extra)), false);
        }
        Ok(Value::Object(request))
    }
}

/// Prints what moving or editing an entry did.
fn print_update(update: &CliUpdateEntryResponse) {
    if update.path == update.previous_path {
        println!("Saved `{}` (status={})", update.path, update.status);
    } else {
        println!(
            "Moved `{}` -> `{}` (status={})",
            update.previous_path, update.path, update.status
        );
    }
    if !update.relinked.is_empty() {
        println!("Links rewritten in: {}", update.relinked.join(", "));
    }
    if update.reminders_moved > 0 {
        println!("{} reminders moved with it", update.reminders_moved);
    }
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

    // The names the owner goes by, so extraction attributes their words to them.
    let owner_names: Vec<String> = list(&settings["owner_names"]).iter().map(text_of).collect();
    println!(
        "\nOwner names: {}",
        if owner_names.is_empty() {
            "none".to_owned()
        } else {
            owner_names.join(", ")
        }
    );
    for (task, label) in [("assistant", "Assistant"), ("extraction", "Extraction")] {
        if let Some(text) = settings["instructions"][task].as_str() {
            let first_line = text.lines().next().unwrap_or_default();
            let more = if text.lines().nth(1).is_some() {
                " …"
            } else {
                ""
            };
            println!("{label} instructions: {first_line}{more}");
        }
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
                text_of(&provider["adapter"]),
                provider["base_url"]
                    .as_str()
                    .map(|url| format!(" at {url}"))
                    .unwrap_or_default(),
                if has_key { ", API key stored" } else { "" }
            );
        }
    }
    if let Some(tasks) = settings["llm"]["tasks"].as_object() {
        for (task, routes) in tasks {
            // A task's models, tried in order.
            let routes: Vec<String> = list(routes)
                .iter()
                .map(|route| {
                    format!(
                        "{} / {}",
                        text_of(&route["provider"]),
                        text_of(&route["model"])
                    )
                })
                .collect();
            if !routes.is_empty() {
                println!("  {task} -> {}", routes.join(", then "));
            }
        }
    }

    println!();
    print_entry_types(&list(&settings["types"]));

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

/// Entry types as the admin API describes them: name, folder and what they allow.
fn print_entry_types(entry_types: &[serde_json::Value]) {
    if entry_types.is_empty() {
        println!("Entry types: none");
        return;
    }
    println!("Entry types:");
    for entry_type in entry_types {
        let mut traits = vec![format!("folder `{}`", text_of(&entry_type["folder"]))];
        if entry_type["due_dates"] == true {
            traits.push("due dates".to_owned());
        }
        if entry_type["schedules"] == true {
            traits.push("schedules".to_owned());
        }
        if entry_type["extractable"] == false {
            traits.push("not extracted".to_owned());
        }
        println!(
            "  {} ({}): {}",
            text_of(&entry_type["name"]),
            traits.join(", "),
            text_of(&entry_type["description"])
        );
    }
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
            r#"{"action":"set_owner_names","names":["Sam"]}"#,
        ])
        .unwrap();
        assert!(matches!(
            apply.command,
            Command::Admin {
                action: AdminCommand::Apply { .. }
            }
        ));
        assert!(CliArgs::try_parse_from(["mnemosyne-cli", "admin", "audit"]).is_err());
        assert!(
            CliArgs::try_parse_from(["mnemosyne-cli", "read", "private", "people/sam.md"]).is_err()
        );
    }

    #[test]
    fn edit_sends_only_what_was_asked_for() {
        let edit = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "edit",
            "people/sam.md",
            "--title",
            "Sam Lee",
            "--clear-stale-after",
            "--extra",
            "team=firmware",
            "--unset",
            "nickname",
            "--status",
            "archived",
        ])
        .unwrap();
        let Command::Edit { path, changes } = edit.command else {
            panic!("edit");
        };
        assert_eq!(path, "people/sam.md");
        assert_eq!(
            changes.into_request().unwrap(),
            serde_json::json!({
                "title": "Sam Lee",
                "stale_after": null,
                "status": "archived",
                "extra": { "team": "firmware", "nickname": null }
            })
        );
        assert!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "edit",
                "a.md",
                "--due",
                "2030-01-01",
                "--clear-due"
            ])
            .is_err()
        );
        assert!(CliArgs::try_parse_from(["mnemosyne-cli", "mv", "a.md", "b.md"]).is_ok());
        assert!(CliArgs::try_parse_from(["mnemosyne-cli", "rm", "a.md"]).is_ok());
        let chat = CliArgs::try_parse_from(["mnemosyne-cli", "chat", "who", "is", "Sam?"]).unwrap();
        assert!(
            matches!(chat.command, Command::Chat { message } if message.join(" ") == "who is Sam?")
        );
    }

    #[test]
    fn rare_options_reach_every_request_field() {
        let remember = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "remember",
            "--type",
            "commitment",
            "--title",
            "Book flights",
            "--body",
            "For March.",
            "--extra",
            "priority=2",
            "--extra",
            "context=trip planning",
        ])
        .unwrap();
        let Command::Remember { extra, .. } = remember.command else {
            panic!("remember");
        };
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

        assert!(
            CliArgs::try_parse_from(["mnemosyne-cli", "commitments", "--space", "family"]).is_err()
        );
    }
}
