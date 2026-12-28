use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use mnemosyne_cli::{
    CliConverseTurn, CliCreateEntryRequest, CliEntryView, CliError, CliFile, CliIngestJob,
    CliIngestRequest, CliMergeEntitiesRequest, CliNotificationPreferenceUpdate,
    CliNotificationPreferenceView, CliPage, CliResolveEntityResponse, CliSearchRequest,
    CliSourceFormat, MnemosyneRestClient,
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

fn print_next_page(next_offset: Option<usize>) {
    if let Some(next_offset) = next_offset {
        println!("More: add --offset {next_offset}");
    }
}

fn print_entry(entry: &CliEntryView) {
    println!("# {} ({})", entry.title, entry.entry_id);
    if let Some(slug) = &entry.slug {
        println!("slug: {slug}");
    }
    println!(
        "type: {} (entity={}) | status: {} | attribution: {}",
        entry.entry_type, entry.is_entity, entry.status, entry.attribution
    );
    if !entry.aliases.is_empty() {
        println!("aliases: {}", entry.aliases.join(", "));
    }
    if !entry.fields.is_empty() {
        println!(
            "fields: {}",
            serde_json::to_string(&entry.fields).unwrap_or_default()
        );
    }
    if !entry.sources.is_empty() {
        println!("sources: {}", entry.sources.join(", "));
    }
    if !entry.outgoing_links.is_empty() {
        let targets: Vec<&str> = entry
            .outgoing_links
            .iter()
            .map(|link| link.target.as_str())
            .collect();
        println!("links: {}", targets.join(", "));
    }
    if !entry.backlinks.is_empty() {
        let sources: Vec<String> = entry
            .backlinks
            .iter()
            .map(|backlink| format!("{} ({})", backlink.source_title, backlink.source_id))
            .collect();
        println!("backlinks: {}", sources.join(", "));
    }
    if !entry.body.trim().is_empty() {
        println!("\n{}", entry.body.trim_end());
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Search entries and entities in `memory.turso`.
    Search {
        /// Free-text search query.
        query: String,
        /// Filter by entry type (repeatable).
        #[arg(long = "type")]
        entry_types: Vec<String>,
        /// Restrict results to identifiable entities.
        #[arg(long)]
        entity_only: bool,
        #[arg(long)]
        include_archived: bool,
        /// Rank staleness as of this date (default: today).
        #[arg(long = "as-of")]
        as_of_date: Option<NaiveDate>,
        #[command(flatten)]
        page: PageArgs,
    },

    /// Create an entry or entity directly in `memory.turso`.
    Create {
        #[arg(long = "type")]
        entry_type: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long, value_parser = ["active", "contested", "stale"])]
        status: Option<String>,
        #[arg(long)]
        sensitive: bool,
        #[arg(long)]
        attribution: Option<ClaimAttribution>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        stale_after: Option<NaiveDate>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long = "alias")]
        aliases: Vec<String>,
        #[arg(long)]
        valid_from: Option<NaiveDate>,
        /// Arbitrary JSON field `KEY=VALUE` (VALUE is JSON or text; repeatable).
        #[arg(long = "field", value_parser = parse_field)]
        fields: Vec<(String, serde_json::Value)>,
    },

    /// Read a canonical entry by its `ent_<ulid>` ID.
    #[command(alias = "read")]
    Get { entry_id: String },

    /// Talk with the assistant: one question, or with none a conversation
    /// read line by line from the terminal (an empty line or Ctrl-D ends it).
    Chat { message: Vec<String> },

    /// Update an entry's metadata, fields, aliases, status, or body.
    Edit {
        entry_id: String,
        #[command(flatten)]
        changes: EntryChanges,
    },

    /// Archive an entry (default) or hard-forget it permanently (`--hard`).
    Rm {
        entry_id: String,
        #[arg(long)]
        hard: bool,
    },

    /// Resolve a mention against identifiable entities.
    Resolve {
        query: String,
        #[arg(long = "type")]
        entry_type: Option<String>,
    },

    /// Merge source entity into target entity in one atomic transaction.
    Merge {
        #[arg(long = "source")]
        source_id: String,
        #[arg(long = "target")]
        target_id: String,
        #[arg(long = "body")]
        merged_body: Option<String>,
    },

    /// Read temporal field history for an entry.
    History {
        entry_id: String,
        #[arg(long)]
        field: Option<String>,
        #[arg(long = "as-of")]
        as_of: Option<NaiveDate>,
    },

    /// Queue a file (or stdin) for extraction; returns at once.
    Ingest {
        path: Option<PathBuf>,
        #[arg(long, default_value = "cli")]
        source_kind: String,
        #[arg(long)]
        source_reference: Option<String>,
        #[arg(long, value_enum, default_value_t = CliSourceFormat::Text)]
        format: CliSourceFormat,
        #[arg(long = "owner")]
        owner_names: Vec<String>,
        #[arg(long)]
        captured_at: Option<chrono::DateTime<chrono::Utc>>,
        #[arg(long)]
        force: bool,
    },

    /// Send any file for the server to read and queue for extraction.
    IngestFile {
        path: PathBuf,
        #[arg(long, default_value = "cli")]
        source_kind: String,
        #[arg(long)]
        source_reference: Option<String>,
        #[arg(long)]
        force: bool,
    },

    /// Print what is said in an audio file (nothing is stored).
    Transcribe { path: PathBuf },

    /// The knowledge graph: entries and the wikilinks between them.
    Graph {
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

    /// Set a reminder for yourself: after a wait, at a time, on a schedule,
    /// or a deadline.
    Remind {
        message: String,
        #[arg(long = "in", conflicts_with_all = ["at", "cron", "due"])]
        wait: Option<String>,
        #[arg(long, conflicts_with_all = ["cron", "due"])]
        at: Option<String>,
        #[arg(long, conflicts_with = "due")]
        cron: Option<String>,
        #[arg(long, conflicts_with = "timezone")]
        due: Option<NaiveDate>,
        #[arg(long)]
        timezone: Option<String>,
        #[arg(long)]
        link: Option<String>,
        #[arg(long = "channel")]
        channels: Vec<String>,
    },

    /// Reminders to come and open deadlines (overdue first).
    Upcoming {
        #[arg(long)]
        link: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },

    /// Cancel a reminder you set (its id from `upcoming`).
    CancelReminder { reminder_id: String },

    /// Mark a reminder done for good (its id from `upcoming`).
    Finish { reminder_id: String },

    /// Bring a sent reminder back later (its id from `reminders`).
    Snooze {
        event_id: String,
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
    /// Make one change, given as JSON.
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
        #[arg(long = "channel")]
        channels: Vec<String>,
        #[arg(long, conflicts_with = "channels")]
        no_channels: bool,
        #[arg(long, value_delimiter = ',')]
        lead_days: Option<Vec<u32>>,
        #[arg(long)]
        remind_on_due_date: Option<bool>,
        #[arg(long)]
        overdue_every: Option<u32>,
        #[arg(long)]
        overdue_horizon: Option<u32>,
        #[arg(long = "at")]
        deliver_at: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
    },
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
        .filter(|token| !token.is_empty())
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
            entity_only,
            include_archived,
            as_of_date,
            page,
        } => {
            let response = client
                .search(&CliSearchRequest {
                    query,
                    entry_types,
                    is_entity: entity_only.then_some(true),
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
                    println!(
                        "[{entry_id}] ({kind}, {status}, score={score:.3}) {title}\n  {snippet}",
                        entry_id = hit.entry_id,
                        kind = hit.entry_type,
                        status = hit.status,
                        score = hit.score,
                        title = hit.title,
                        snippet = hit.snippet,
                    );
                }
                print_next_page(response.page.and_then(|page| page.next_offset));
            }
        }
        Command::Create {
            entry_type,
            title,
            slug,
            body,
            status,
            sensitive,
            attribution,
            author,
            stale_after,
            sources,
            aliases,
            valid_from,
            fields,
        } => {
            let fields: BTreeMap<String, serde_json::Value> = fields.into_iter().collect();
            let entry = client
                .create_entry(&CliCreateEntryRequest {
                    entry_type,
                    title,
                    slug,
                    body,
                    status,
                    sensitive,
                    attribution,
                    author,
                    stale_after,
                    fields,
                    sources,
                    aliases,
                    valid_from,
                })
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                print_entry(&entry);
            }
        }
        Command::Get { entry_id } => {
            let entry = client.get_entry(&entry_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                print_entry(&entry);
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
        Command::Edit { entry_id, changes } => {
            let changes = changes
                .into_request()
                .map_err(|error| CliError::Config(format!("cannot read the new body: {error}")))?;
            let updated = client.update_entry(&entry_id, &changes).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Saved `{}` ({}, status={})",
                    updated.entry_id, updated.title, updated.status
                );
            }
        }
        Command::Rm { entry_id, hard } => {
            let deleted = client.delete_entry(&entry_id, hard).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&deleted)?);
            } else {
                println!("Entry `{}`: {}", deleted.entry_id, deleted.mode);
                if !deleted.dangling_links_from.is_empty() {
                    println!(
                        "Links to it now lead nowhere in: {}",
                        deleted.dangling_links_from.join(", ")
                    );
                }
            }
        }
        Command::Resolve { query, entry_type } => {
            let resolved = client.resolve_entity(&query, entry_type.as_deref()).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&resolved)?);
            } else {
                match resolved {
                    CliResolveEntityResponse::Exact { entity } => {
                        println!(
                            "exact: {} ({}, {})",
                            entity.entry_id, entity.entry_type, entity.title
                        );
                    }
                    CliResolveEntityResponse::Ambiguous { candidates } => {
                        println!("ambiguous ({} candidates):", candidates.len());
                        for candidate in candidates {
                            println!(
                                "  - {} ({}, {})",
                                candidate.entry_id, candidate.entry_type, candidate.title
                            );
                        }
                    }
                    CliResolveEntityResponse::NotFound => println!("not_found"),
                }
            }
        }
        Command::Merge {
            source_id,
            target_id,
            merged_body,
        } => {
            let merged = client
                .merge_entities(&CliMergeEntitiesRequest {
                    source_id,
                    target_id,
                    merged_body,
                })
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&merged)?);
            } else {
                println!(
                    "Merged `{}` into `{}` ({} link(s) rewritten across {} entry/entries)",
                    merged.source_id,
                    merged.target_id,
                    merged.links_rewritten,
                    merged.updated_entries.len()
                );
            }
        }
        Command::History {
            entry_id,
            field,
            as_of,
        } => {
            let history = client
                .entity_history(&entry_id, field.as_deref(), as_of)
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&history)?);
            } else if history.records.is_empty() {
                println!("No history records.");
            } else {
                for record in &history.records {
                    println!(
                        "{}: {} = {} (from={:?}, to={:?})",
                        record.recorded_at,
                        record.field_name,
                        record.value,
                        record.valid_from,
                        record.valid_to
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
        Command::Graph { include_archived } => {
            let graph = client.graph(include_archived).await?;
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
            due,
            timezone,
            link,
            channels,
        } => {
            let mut request = serde_json::json!({ "message": message });
            if let Some(due) = due {
                request["due"] = serde_json::json!(due);
            }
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
                let when = match view["due"].as_str() {
                    Some(due) => format!("due {due}"),
                    None => format!("next {}", text_of(&view["next_fire_at"])),
                };
                println!(
                    "Reminder {} set: {} ({}), {when}",
                    text_of(&view["reminder_id"]),
                    text_of(&view["message"]),
                    text_of(&view["repeat"]),
                );
            }
        }
        Command::Upcoming { link, page } => {
            let listing = client
                .upcoming_reminders(link.as_deref(), page.into())
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&listing)?);
            } else {
                let reminders = listing["reminders"].as_array().cloned().unwrap_or_default();
                if reminders.is_empty() {
                    println!("Nothing to come.");
                }
                for reminder in &reminders {
                    let when = match reminder["due"].as_str() {
                        Some(due) => format!("due {due}"),
                        None => text_of(&reminder["next_fire_at"]),
                    };
                    println!(
                        "{when} {} ({}) {}{}",
                        reminder["reminder_id"].as_str().unwrap_or("-"),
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
        Command::Finish { reminder_id } => {
            let view = client.finish_reminder(&reminder_id).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("Done: {}", text_of(&view["message"]));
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
    #[arg(long)]
    title: Option<String>,
    #[arg(long, conflicts_with = "clear_slug")]
    slug: Option<String>,
    #[arg(long)]
    clear_slug: bool,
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
    #[arg(long)]
    sensitive: Option<bool>,
    #[arg(long, conflicts_with = "clear_stale_after")]
    stale_after: Option<NaiveDate>,
    #[arg(long)]
    clear_stale_after: bool,
    #[arg(long, value_parser = ["stated-by-owner", "stated-by-other", "ai-inferred"])]
    attribution: Option<String>,
    #[arg(long, conflicts_with = "clear_author")]
    author: Option<String>,
    #[arg(long)]
    clear_author: bool,
    /// Replaces the sources (repeatable).
    #[arg(long = "source")]
    sources: Vec<String>,
    /// Replaces the aliases (repeatable).
    #[arg(long = "alias")]
    aliases: Vec<String>,
    /// Effective date for tracked field changes.
    #[arg(long)]
    valid_from: Option<NaiveDate>,
    /// Set a field of your own, `KEY=VALUE` (VALUE is JSON or text; repeatable).
    #[arg(long = "field", value_parser = parse_field)]
    fields: Vec<(String, serde_json::Value)>,
    /// Remove a field of your own (repeatable).
    #[arg(long = "unset")]
    unset: Vec<String>,
}

impl EntryChanges {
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
        put("title", self.title.map(Value::from), false);
        put("slug", self.slug.map(Value::from), self.clear_slug);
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
        put("sensitive", self.sensitive.map(Value::from), false);
        put(
            "stale_after",
            self.stale_after.map(|date| json!(date)),
            self.clear_stale_after,
        );
        put("attribution", self.attribution.map(Value::from), false);
        put("author", self.author.map(Value::from), self.clear_author);
        if !self.sources.is_empty() {
            put("sources", Some(json!(self.sources)), false);
        }
        if !self.aliases.is_empty() {
            put("aliases", Some(json!(self.aliases)), false);
        }
        put("valid_from", self.valid_from.map(|date| json!(date)), false);
        let mut fields = serde_json::Map::new();
        for (key, value) in self.fields {
            fields.insert(key, value);
        }
        for key in self.unset {
            fields.insert(key, Value::Null);
        }
        if !fields.is_empty() {
            put("fields", Some(Value::Object(fields)), false);
        }
        Ok(Value::Object(request))
    }
}

/// Parses `--field KEY=VALUE`: VALUE as JSON when it parses, else as text.
fn parse_field(text: &str) -> Result<(String, serde_json::Value), String> {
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
}

fn print_entry_types(entry_types: &[serde_json::Value]) {
    if entry_types.is_empty() {
        println!("Entry types: none");
        return;
    }
    println!("Entry types:");
    for entry_type in entry_types {
        let mut traits = vec![if entry_type["identifiable"] == true {
            "entity".to_owned()
        } else {
            "note".to_owned()
        }];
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
            "decision",
            "--entity-only",
            "--limit",
            "5",
        ])
        .unwrap();
        assert!(search.json);
        assert!(matches!(
            search.command,
            Command::Search {
                entity_only: true,
                ..
            }
        ));

        let create = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token-file",
            "/run/secrets/mnemosyne-token",
            "create",
            "--type",
            "person",
            "--title",
            "Aram Grigoryan",
            "--alias",
            "Aram",
            "--field",
            "role=engineer",
            "--body",
            "Works on Atlas.",
            "--attribution",
            "stated-by-owner",
        ])
        .unwrap();
        assert!(matches!(create.command, Command::Create { .. }));

        let resolve = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token",
            "mem_test_token_12345",
            "resolve",
            "Aram",
            "--type",
            "person",
        ])
        .unwrap();
        assert!(matches!(resolve.command, Command::Resolve { .. }));

        let merge = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "--token",
            "mem_test_token_12345",
            "merge",
            "--source",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--target",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAW",
        ])
        .unwrap();
        assert!(matches!(merge.command, Command::Merge { .. }));

        let history = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "history",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--field",
            "role",
            "--as-of",
            "2026-06-01",
        ])
        .unwrap();
        assert!(matches!(history.command, Command::History { .. }));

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
    }

    #[test]
    fn reminder_commands_parse() {
        let deadline = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "remind",
            "File taxes",
            "--due",
            "2027-03-09",
            "--link",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        ])
        .unwrap();
        assert!(matches!(
            deadline.command,
            Command::Remind {
                due: Some(_),
                wait: None,
                ..
            }
        ));
        assert!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "remind",
                "File taxes",
                "--due",
                "2027-03-09",
                "--in",
                "10m",
            ])
            .is_err()
        );
        let upcoming = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "upcoming",
            "--link",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        ])
        .unwrap();
        assert!(matches!(
            upcoming.command,
            Command::Upcoming { link: Some(_), .. }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "finish", "0123456789abcdef"])
                .unwrap()
                .command,
            Command::Finish { .. }
        ));
    }

    #[test]
    fn edit_sends_only_what_was_asked_for() {
        let edit = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "edit",
            "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--title",
            "Sam Lee",
            "--clear-stale-after",
            "--field",
            "team=firmware",
            "--unset",
            "nickname",
            "--status",
            "archived",
        ])
        .unwrap();
        let Command::Edit { entry_id, changes } = edit.command else {
            panic!("edit");
        };
        assert_eq!(entry_id, "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV");
        assert_eq!(
            changes.into_request().unwrap(),
            serde_json::json!({
                "title": "Sam Lee",
                "stale_after": null,
                "status": "archived",
                "fields": { "team": "firmware", "nickname": null }
            })
        );
        assert!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "rm",
                "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
                "--hard"
            ])
            .is_ok()
        );
        let chat = CliArgs::try_parse_from(["mnemosyne-cli", "chat", "who", "is", "Sam?"]).unwrap();
        assert!(
            matches!(chat.command, Command::Chat { message } if message.join(" ") == "who is Sam?")
        );
    }

    #[test]
    fn rare_options_reach_every_request_field() {
        let create = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "create",
            "--type",
            "project",
            "--title",
            "Book flights",
            "--body",
            "For March.",
            "--field",
            "priority=2",
            "--field",
            "context=trip planning",
        ])
        .unwrap();
        let Command::Create { fields, .. } = create.command else {
            panic!("create");
        };
        assert_eq!(
            fields,
            [
                ("priority".to_owned(), serde_json::json!(2)),
                ("context".to_owned(), serde_json::json!("trip planning")),
            ]
        );
        assert!(parse_field("no-equals-sign").is_err());
        assert!(parse_field("=value").is_err());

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
    }
}
