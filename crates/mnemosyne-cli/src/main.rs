use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use mnemosyne_cli::{
    CliCaptureRequest, CliConverseTurn, CliCreateEntryRequest, CliEntryView, CliError, CliFile,
    CliIngestJob, CliIngestRequest, CliMergeEntitiesRequest, CliNotificationPreferenceUpdate,
    CliNotificationPreferenceView, CliPage, CliResolveEntityResponse, CliSearchRequest,
    CliSourceFormat, MnemosyneRestClient, write_obsidian_bundle,
};
use mnemosyne_core::{
    ChangeSet, ClaimAttribution, ClarificationAnswer, ClarificationKind, ClarificationResponse,
    EntryId,
};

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
        "Extracted with {}: {} changeset(s), {} proposed, {} duplicate(s), {} rejected",
        report.extracted_by.as_deref().unwrap_or("no model"),
        report.changeset_ids.len(),
        report.proposed.len(),
        report.duplicates.len(),
        report.rejected.len()
    );
    if !report.changeset_ids.is_empty() {
        println!("ChangeSets: {}", report.changeset_ids.join(", "));
    }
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
    Transcribe {
        path: PathBuf,
        #[arg(long)]
        sensitive: bool,
    },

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

    /// Entity operations (`resolve`, `merge`, `dossier`, `history`).
    Entity {
        #[command(subcommand)]
        action: EntityCommand,
    },

    /// Relational table operations (`list`, `create`, `get`, `insert`, `update`, `archive`, `query`).
    Table {
        #[command(subcommand)]
        action: TableCommand,
    },

    /// Content-addressed binary attachment operations (`put`, `get`).
    Attach {
        #[command(subcommand)]
        action: AttachCommand,
    },

    /// Route text or a file through the v2 Capture Pipeline into an atomic ChangeSet.
    Capture {
        /// Path to a text/markdown/chat-json file, or `-` for stdin (omit when using `--text`).
        path: Option<PathBuf>,
        /// Inline text to capture instead of reading a file.
        #[arg(long)]
        text: Option<String>,
        #[arg(long, default_value = "cli")]
        source_kind: String,
        #[arg(long)]
        source_reference: Option<String>,
        #[arg(long, value_enum, default_value_t = CliSourceFormat::Text)]
        format: CliSourceFormat,
        #[arg(long = "attach")]
        attachment_refs: Vec<String>,
        #[arg(long = "owner")]
        owner_names: Vec<String>,
        #[arg(long)]
        captured_at: Option<chrono::DateTime<chrono::Utc>>,
        #[arg(long)]
        sensitive: bool,
    },

    /// Inspect, resolve, commit, reject, or revert ChangeSets.
    Changeset {
        #[command(subcommand)]
        action: ChangesetCommand,
    },

    /// Manage unified triggers (`list`, `create`, `get`, `done`, `snooze`, `dismiss`).
    Trigger {
        #[command(subcommand)]
        action: TriggerCommand,
    },

    /// View your attention briefing (due triggers, drift warnings, stale entries, or entity context).
    Brief {
        #[arg(long, value_parser = ["today", "week", "context"], default_value = "today")]
        scope: String,
        #[arg(long = "entity")]
        entity_id: Option<String>,
    },

    /// Ask a natural-language question over tables, dossiers, briefings, and search.
    Ask {
        question: Vec<String>,
        #[arg(long = "as-of")]
        as_of: Option<NaiveDate>,
        #[arg(long)]
        allow_raw_fallback: bool,
        #[arg(long)]
        sensitive: bool,
    },

    /// Run a deterministic analysis preset (`entity_dossier_brief`, `budget_vs_actual`, `self_patterns`).
    Analyze {
        #[arg(long)]
        preset: Option<String>,
        #[arg(long = "entity")]
        entity_id: Option<String>,
        #[arg(long)]
        allow_raw_fallback: bool,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long = "json-body")]
        json_body: Option<String>,
    },

    /// Export memory.turso to Obsidian/OKF Markdown + CSV or canonical JSON.
    Export {
        #[command(subcommand)]
        action: ExportCommand,
    },
}

#[derive(Debug, Subcommand)]
enum EntityCommand {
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
    /// Read the full entity dossier (profile, field history, backlinked notes, related table rows).
    Dossier { entry_id: String },
    /// Read temporal field history for an entry.
    History {
        entry_id: String,
        #[arg(long)]
        field: Option<String>,
        #[arg(long = "as-of")]
        as_of: Option<NaiveDate>,
    },
}

#[derive(Debug, Subcommand)]
enum TableCommand {
    /// List relational tables.
    List {
        #[arg(long)]
        include_archived: bool,
    },
    /// Create a relational table from a JSON schema file or `--json-body`.
    Create {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long = "json-body")]
        json_body: Option<String>,
    },
    /// Get a table schema, or a single row if `--row` is passed.
    Get {
        slug: String,
        #[arg(long)]
        row: Option<String>,
    },
    /// Insert a row into a table (`--cell KEY=VALUE` or `--cells-json`).
    Insert {
        slug: String,
        #[arg(long = "cell", value_parser = parse_field)]
        cells: Vec<(String, serde_json::Value)>,
        #[arg(long = "cells-json")]
        cells_json: Option<String>,
        #[arg(long)]
        source: Option<String>,
    },
    /// Update a row in a table (`--cell KEY=VALUE`, `--unset KEY`, `--source`).
    Update {
        slug: String,
        row_id: String,
        #[arg(long = "cell", value_parser = parse_field)]
        cells: Vec<(String, serde_json::Value)>,
        #[arg(long = "unset")]
        unset: Vec<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        clear_source: bool,
    },
    /// Archive a table, or archive/delete a row when `--row` is given.
    Archive {
        slug: String,
        #[arg(long)]
        row: Option<String>,
        #[arg(long)]
        hard: bool,
        #[arg(long)]
        force: bool,
    },
    /// Query tables using a typed QuerySpec JSON (`--file`, `--spec`, or `--from`).
    Query {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        limit: Option<u16>,
    },
}

#[derive(Debug, Subcommand)]
enum AttachCommand {
    /// Upload a binary attachment and return its `attachment:<sha256>` ref.
    Put {
        path: PathBuf,
        #[arg(long)]
        filename: Option<String>,
        #[arg(long)]
        mime: Option<String>,
    },
    /// Download a binary attachment by SHA-256 hex digest.
    Get {
        sha256: String,
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ChangesetCommand {
    /// List ChangeSets, newest first.
    List {
        #[arg(long, value_parser = ["needs_clarification", "pending_review", "applied", "reverted", "rejected"])]
        status: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Inspect one ChangeSet by `chg_<ulid>`.
    Get { changeset_id: String },
    /// Resolve clarification questions on a ChangeSet (`--answer QID=VAL` or `--answers-json`).
    Resolve {
        changeset_id: String,
        #[arg(long = "answer", value_parser = parse_answer)]
        answers: Vec<ClarificationResponse>,
        #[arg(long = "answers-json")]
        answers_json: Option<String>,
    },
    /// Atomically commit a `pending_review` ChangeSet.
    Commit {
        changeset_id: String,
        #[arg(long = "edited-operations")]
        edited_operations: Option<String>,
    },
    /// Reject a `pending_review` or `needs_clarification` ChangeSet.
    Reject {
        changeset_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Atomically revert an `applied` ChangeSet using its undo log.
    Revert { changeset_id: String },
}

#[derive(Debug, Subcommand)]
enum TriggerCommand {
    /// List unified triggers.
    List {
        #[arg(long, value_parser = ["armed", "fired", "snoozed", "done", "dismissed"])]
        state: Option<String>,
        #[arg(long = "kind", value_parser = ["once", "cron", "deadline", "data_date_relative", "data_threshold", "drift", "context"])]
        condition_kind: Option<String>,
        #[arg(long = "entity")]
        context_entity_id: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Create a unified trigger from a JSON file or `--json-body`.
    Create {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long = "json-body")]
        json_body: Option<String>,
    },
    /// Get a trigger and its attention events.
    Get { trigger_id: String },
    /// Mark a trigger done.
    Done { trigger_id: String },
    /// Snooze a trigger (`--in 10m` or `--until <rfc3339>`).
    Snooze {
        trigger_id: String,
        #[arg(long = "in")]
        wait: Option<String>,
        #[arg(long)]
        until: Option<String>,
    },
    /// Dismiss a trigger.
    Dismiss { trigger_id: String },
}

#[derive(Debug, Subcommand)]
enum ExportCommand {
    /// Export memory.turso as Obsidian OKF Markdown + CSV files under `<output-dir>`.
    Obsidian {
        output_dir: PathBuf,
        #[arg(long)]
        include_archived: bool,
    },
    /// Export a canonical JSON snapshot to `<output-file>` (or `-` for stdout).
    Json {
        output_file: PathBuf,
        #[arg(long)]
        include_archived: bool,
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
        Command::Transcribe { path, sensitive } => {
            let transcript = client.transcribe(file_at(&path)?, sensitive).await?;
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
        Command::Entity { action } => match action {
            EntityCommand::Resolve { query, entry_type } => {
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
            EntityCommand::Merge {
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
            EntityCommand::Dossier { entry_id } => {
                let dossier = client.entity_dossier(&entry_id).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&dossier)?);
                } else {
                    print_entity_dossier(&dossier);
                }
            }
            EntityCommand::History {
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
        },
        Command::Table { action } => match action {
            TableCommand::List { include_archived } => {
                let listing = client.list_tables(include_archived).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&listing)?);
                } else {
                    let tables = listing["tables"].as_array().cloned().unwrap_or_default();
                    if tables.is_empty() {
                        println!("No tables.");
                    } else {
                        for table in tables {
                            println!(
                                "{} ({}, policy={}, status={}) — {} column(s)",
                                text_of(&table["slug"]),
                                text_of(&table["title"]),
                                text_of(&table["review_policy"]),
                                text_of(&table["status"]),
                                table["columns"].as_array().map_or(0, Vec::len)
                            );
                        }
                    }
                }
            }
            TableCommand::Create { file, json_body } => {
                let payload = read_json_input(file.as_deref(), json_body.as_deref())?;
                let created = client.create_table(&payload).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&created)?);
                } else {
                    println!(
                        "Created table `{}` ({})",
                        text_of(&created["slug"]),
                        text_of(&created["title"])
                    );
                }
            }
            TableCommand::Get { slug, row } => {
                let value = match row {
                    Some(row_id) => client.get_row(&slug, &row_id).await?,
                    None => client.get_table(&slug).await?,
                };
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
            TableCommand::Insert {
                slug,
                cells,
                cells_json,
                source,
            } => {
                let cell_value = match cells_json {
                    Some(raw) => serde_json::from_str::<serde_json::Value>(&raw)?,
                    None => {
                        let map: serde_json::Map<String, serde_json::Value> =
                            cells.into_iter().collect();
                        serde_json::Value::Object(map)
                    }
                };
                let inserted = client
                    .insert_row(&slug, &cell_value, source.as_deref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&inserted)?);
                } else {
                    println!(
                        "Inserted row `{}` into `{slug}`",
                        text_of(&inserted["row_id"])
                    );
                }
            }
            TableCommand::Update {
                slug,
                row_id,
                cells,
                unset,
                source,
                clear_source,
            } => {
                let mut body = serde_json::Map::new();
                if !cells.is_empty() || !unset.is_empty() {
                    let mut cell_map = serde_json::Map::new();
                    for (k, v) in cells {
                        cell_map.insert(k, v);
                    }
                    for k in unset {
                        cell_map.insert(k, serde_json::Value::Null);
                    }
                    body.insert("cells".to_owned(), serde_json::Value::Object(cell_map));
                }
                if let Some(src) = source {
                    body.insert("source".to_owned(), serde_json::Value::String(src));
                } else if clear_source {
                    body.insert("source".to_owned(), serde_json::Value::Null);
                }
                let updated = client
                    .update_row(&slug, &row_id, &serde_json::Value::Object(body))
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&updated)?);
                } else {
                    println!("Updated row `{}` in `{slug}`", text_of(&updated["row_id"]));
                }
            }
            TableCommand::Archive {
                slug,
                row,
                hard,
                force,
            } => {
                let outcome = match row {
                    Some(row_id) => client.archive_row(&slug, &row_id, hard, force).await?,
                    None => client.archive_table(&slug).await?,
                };
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            }
            TableCommand::Query {
                file,
                spec,
                from,
                limit,
            } => {
                let payload = if file.is_some() || spec.is_some() {
                    read_json_input(file.as_deref(), spec.as_deref())?
                } else if let Some(table) = from {
                    let mut obj = serde_json::json!({ "from": table });
                    if let Some(lim) = limit {
                        obj["limit"] = serde_json::json!(lim);
                    }
                    obj
                } else {
                    return Err(CliError::Config(
                        "pass `--file`, `--spec`, or `--from <table-slug>`".to_owned(),
                    ));
                };
                let result = client.query_tables(&payload).await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
        },
        Command::Attach { action } => match action {
            AttachCommand::Put {
                path,
                filename,
                mime,
            } => {
                let bytes = fs::read(&path).map_err(|error| {
                    CliError::Config(format!("unable to read `{}`: {error}", path.display()))
                })?;
                let derived_name = filename.or_else(|| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                });
                let meta = client
                    .put_attachment(bytes, derived_name.as_deref(), mime.as_deref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&meta)?);
                } else {
                    println!(
                        "{} ({}, {} bytes)",
                        meta.attachment_ref, meta.mime, meta.byte_length
                    );
                }
            }
            AttachCommand::Get { sha256, output } => {
                let (bytes, mime) = client.get_attachment(&sha256).await?;
                if let Some(out_path) = output {
                    fs::write(&out_path, &bytes).map_err(|error| {
                        CliError::Config(format!(
                            "unable to write `{}`: {error}",
                            out_path.display()
                        ))
                    })?;
                    println!(
                        "Wrote {} bytes ({}) to `{}`",
                        bytes.len(),
                        mime.as_deref().unwrap_or("application/octet-stream"),
                        out_path.display()
                    );
                } else {
                    use std::io::Write as _;
                    std::io::stdout().write_all(&bytes).map_err(|error| {
                        CliError::Config(format!("failed writing to stdout: {error}"))
                    })?;
                }
            }
        },
        Command::Capture {
            path,
            text,
            source_kind,
            source_reference,
            format,
            attachment_refs,
            owner_names,
            captured_at,
            sensitive,
        } => {
            let content = if let Some(inline) = text {
                inline
            } else {
                let from_stdin = path.as_deref().is_none_or(|p| p.as_os_str() == "-");
                if from_stdin {
                    let mut buffer = String::new();
                    std::io::stdin()
                        .read_to_string(&mut buffer)
                        .map_err(|error| {
                            CliError::Config(format!("unable to read stdin: {error}"))
                        })?;
                    buffer
                } else {
                    let file = path.as_ref().expect("checked above");
                    fs::read_to_string(file).map_err(|error| {
                        CliError::Config(format!("unable to read `{}`: {error}", file.display()))
                    })?
                }
            };
            let source_reference = source_reference.unwrap_or_else(|| match &path {
                Some(file) if file.as_os_str() != "-" => file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.display().to_string()),
                _ => "cli-capture".to_owned(),
            });
            let cs = client
                .capture(&CliCaptureRequest {
                    source_kind,
                    source_reference,
                    format,
                    content,
                    attachment_refs,
                    captured_at,
                    owner_names,
                    sensitive,
                })
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&cs)?);
            } else {
                print_changeset(&cs);
            }
        }
        Command::Changeset { action } => match action {
            ChangesetCommand::List { status, page } => {
                let listing = client
                    .list_changesets(status.as_deref(), page.into())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&listing)?);
                } else if listing.changesets.is_empty() {
                    println!("No changesets.");
                } else {
                    for cs in &listing.changesets {
                        println!(
                            "{} [{}] {} — {} ({} op(s))",
                            cs.id,
                            cs.status,
                            cs.source_reference,
                            cs.summary,
                            cs.operations.len()
                        );
                    }
                    print_next_page(listing.page.and_then(|p| p.next_offset));
                }
            }
            ChangesetCommand::Get { changeset_id } => {
                let cs = client.get_changeset(&changeset_id).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&cs)?);
                } else {
                    print_changeset(&cs);
                }
            }
            ChangesetCommand::Resolve {
                changeset_id,
                answers,
                answers_json,
            } => {
                let parsed_answers: Vec<ClarificationResponse> = match answers_json {
                    Some(raw) => serde_json::from_str(&raw)?,
                    None if !answers.is_empty() => answers,
                    None => {
                        return Err(CliError::Config(
                            "provide `--answer QUESTION_ID=VALUE` or `--answers-json [...]`"
                                .to_owned(),
                        ));
                    }
                };
                let cs = client
                    .resolve_changeset(&changeset_id, &parsed_answers)
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&cs)?);
                } else {
                    print_changeset(&cs);
                }
            }
            ChangesetCommand::Commit {
                changeset_id,
                edited_operations,
            } => {
                let edited = match edited_operations {
                    Some(raw) => Some(serde_json::from_str::<serde_json::Value>(&raw)?),
                    None => None,
                };
                let cs = client
                    .commit_changeset(&changeset_id, edited.as_ref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&cs)?);
                } else {
                    print_changeset(&cs);
                }
            }
            ChangesetCommand::Reject {
                changeset_id,
                reason,
            } => {
                let cs = client
                    .reject_changeset(&changeset_id, reason.as_deref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&cs)?);
                } else {
                    print_changeset(&cs);
                }
            }
            ChangesetCommand::Revert { changeset_id } => {
                let cs = client.revert_changeset(&changeset_id).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&cs)?);
                } else {
                    print_changeset(&cs);
                }
            }
        },
        Command::Trigger { action } => match action {
            TriggerCommand::List {
                state,
                condition_kind,
                context_entity_id,
                page,
            } => {
                let listing = client
                    .list_triggers(
                        state.as_deref(),
                        condition_kind.as_deref(),
                        context_entity_id.as_deref(),
                        page.into(),
                    )
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&listing)?);
                } else {
                    let triggers = listing["triggers"].as_array().cloned().unwrap_or_default();
                    if triggers.is_empty() {
                        println!("No triggers.");
                    } else {
                        for trig in triggers {
                            println!(
                                "{} [{} / {} / {}] {}",
                                text_of(&trig["trigger_id"]),
                                text_of(&trig["state"]),
                                text_of(&trig["condition"]["kind"]),
                                text_of(&trig["delivery_mode"]),
                                text_of(&trig["title"]),
                            );
                        }
                    }
                }
            }
            TriggerCommand::Create { file, json_body } => {
                let payload = read_json_input(file.as_deref(), json_body.as_deref())?;
                let created = client.create_trigger(&payload).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&created)?);
                } else {
                    println!(
                        "Created trigger {} ({})",
                        text_of(&created["trigger_id"]),
                        text_of(&created["title"])
                    );
                }
            }
            TriggerCommand::Get { trigger_id } => {
                let view = client.get_trigger(&trigger_id).await?;
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            TriggerCommand::Done { trigger_id } => {
                let view = client.done_trigger(&trigger_id).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&view)?);
                } else {
                    println!("Trigger {} done.", text_of(&view["trigger_id"]));
                }
            }
            TriggerCommand::Snooze {
                trigger_id,
                wait,
                until,
            } => {
                let view = client
                    .snooze_trigger(&trigger_id, wait.as_deref(), until.as_deref())
                    .await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&view)?);
                } else {
                    println!("Trigger {} snoozed.", text_of(&view["trigger_id"]));
                }
            }
            TriggerCommand::Dismiss { trigger_id } => {
                let view = client.dismiss_trigger(&trigger_id).await?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&view)?);
                } else {
                    println!("Trigger {} dismissed.", text_of(&view["trigger_id"]));
                }
            }
        },
        Command::Brief { scope, entity_id } => {
            let report = client
                .get_briefing(Some(&scope), entity_id.as_deref())
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_briefing(&report);
            }
        }
        Command::Ask {
            question,
            as_of,
            allow_raw_fallback,
            sensitive,
        } => {
            let q = question.join(" ");
            if q.trim().is_empty() {
                return Err(CliError::Config("question cannot be empty".to_owned()));
            }
            let mut body = serde_json::json!({
                "question": q,
                "allow_raw_fallback": allow_raw_fallback,
            });
            if sensitive {
                body["sensitive"] = serde_json::json!(true);
            }
            if let Some(date) = as_of {
                body["as_of"] = serde_json::json!(date);
            }
            let response = client.ask(&body).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print_analysis_response(&response);
            }
        }
        Command::Analyze {
            preset,
            entity_id,
            allow_raw_fallback,
            file,
            json_body,
        } => {
            let payload = if file.is_some() || json_body.is_some() {
                read_json_input(file.as_deref(), json_body.as_deref())?
            } else if let Some(preset_name) = preset {
                let mut obj = serde_json::json!({
                    "preset": preset_name,
                    "allow_raw_fallback": allow_raw_fallback,
                });
                if let Some(eid) = entity_id {
                    obj["entity_id"] = serde_json::json!(eid);
                }
                obj
            } else {
                return Err(CliError::Config(
                    "pass `--preset`, `--file`, or `--json-body`".to_owned(),
                ));
            };
            let response = client.analyze(&payload).await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print_analysis_response(&response);
            }
        }
        Command::Export { action } => match action {
            ExportCommand::Obsidian {
                output_dir,
                include_archived,
            } => {
                let bundle = client.export_obsidian(include_archived).await?;
                let written = write_obsidian_bundle(&output_dir, &bundle)?;
                if output_json {
                    println!("{}", serde_json::to_string_pretty(&bundle)?);
                } else {
                    println!(
                        "Exported {} entries and {} table(s) ({} file(s)) to `{}`",
                        bundle.entry_count,
                        bundle.table_count,
                        written.len(),
                        output_dir.display()
                    );
                }
            }
            ExportCommand::Json {
                output_file,
                include_archived,
            } => {
                let snapshot = client.export_json(include_archived).await?;
                let pretty = serde_json::to_string_pretty(&snapshot)?;
                if output_file.as_os_str() == "-" {
                    println!("{pretty}");
                } else {
                    if let Some(parent) = output_file.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        fs::create_dir_all(parent).map_err(|error| {
                            CliError::Config(format!(
                                "cannot create directory `{}`: {error}",
                                parent.display()
                            ))
                        })?;
                    }
                    fs::write(&output_file, format!("{pretty}\n")).map_err(|error| {
                        CliError::Config(format!(
                            "cannot write `{}`: {error}",
                            output_file.display()
                        ))
                    })?;
                    println!("Exported JSON snapshot to `{}`", output_file.display());
                }
            }
        },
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

fn parse_answer(text: &str) -> Result<ClarificationResponse, String> {
    let (question_id, raw_val) = text
        .split_once('=')
        .ok_or_else(|| format!("expected QUESTION_ID=VALUE, got `{text}`"))?;
    let question_id = question_id.trim();
    if question_id.is_empty() {
        return Err("question_id cannot be empty".to_owned());
    }
    let trimmed = raw_val.trim();
    let answer = if trimmed.starts_with('{') {
        serde_json::from_str::<ClarificationAnswer>(trimmed)
            .map_err(|err| format!("invalid clarification answer JSON: {err}"))?
    } else if trimmed.eq_ignore_ascii_case("skip") {
        ClarificationAnswer::SkipOperation
    } else if trimmed.eq_ignore_ascii_case("create") {
        ClarificationAnswer::CreateNewEntity {
            title: None,
            entry_type: None,
        }
    } else if trimmed.starts_with("ent_") {
        let entry_id = EntryId::new(trimmed).map_err(|err| err.to_string())?;
        ClarificationAnswer::SelectEntity { entry_id }
    } else {
        let value =
            serde_json::from_str(trimmed).unwrap_or_else(|_| serde_json::Value::from(trimmed));
        ClarificationAnswer::ProvideField { value }
    };
    Ok(ClarificationResponse {
        question_id: question_id.to_owned(),
        answer,
    })
}

fn read_json_input(
    file: Option<&std::path::Path>,
    inline: Option<&str>,
) -> Result<serde_json::Value, CliError> {
    let text = match (file, inline) {
        (Some(path), None) if path.as_os_str() == "-" => {
            let mut buffer = String::new();
            std::io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|error| CliError::Config(format!("unable to read stdin: {error}")))?;
            buffer
        }
        (Some(path), None) => fs::read_to_string(path).map_err(|error| {
            CliError::Config(format!("unable to read `{}`: {error}", path.display()))
        })?,
        (None, Some("-")) => {
            let mut buffer = String::new();
            std::io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|error| CliError::Config(format!("unable to read stdin: {error}")))?;
            buffer
        }
        (None, Some(raw)) => raw.to_owned(),
        (Some(_), Some(_)) => {
            return Err(CliError::Config(
                "pass either `--file` or `--json-body`/`--spec`, not both".to_owned(),
            ));
        }
        (None, None) => {
            return Err(CliError::Config(
                "pass `--file <path>` or `--json-body <json>`".to_owned(),
            ));
        }
    };
    Ok(serde_json::from_str(&text)?)
}

fn print_entity_dossier(dossier: &serde_json::Value) {
    let entry = &dossier["entry"];
    println!(
        "# {} ({}) [{}]",
        text_of(&entry["title"]),
        text_of(&entry["entry_id"]),
        text_of(&entry["entry_type"])
    );
    if let Some(aliases) = entry["aliases"].as_array()
        && !aliases.is_empty()
    {
        let list: Vec<String> = aliases.iter().map(text_of).collect();
        println!("aliases: {}", list.join(", "));
    }
    if let Some(fields) = entry["fields"].as_object()
        && !fields.is_empty()
    {
        println!(
            "fields: {}",
            serde_json::to_string(fields).unwrap_or_default()
        );
    }
    if let Some(history) = dossier["field_history"].as_array()
        && !history.is_empty()
    {
        println!("\nField History:");
        for item in history {
            println!(
                "  - {} = {} ({} .. {})",
                text_of(&item["field_name"]),
                item["value"],
                text_of(&item["valid_from"]),
                text_of(&item["valid_to"])
            );
        }
    }
    if let Some(notes) = dossier["backlinked_notes"].as_array()
        && !notes.is_empty()
    {
        println!("\nBacklinked Notes:");
        for note in notes {
            println!(
                "  - {} ({})",
                text_of(&note["entry"]["title"]),
                text_of(&note["entry"]["entry_id"])
            );
        }
    }
    if let Some(slices) = dossier["table_slices"].as_array()
        && !slices.is_empty()
    {
        println!("\nRelated Table Slices:");
        for slice in slices {
            let rows = slice["rows"].as_array().map_or(0, Vec::len);
            println!(
                "  - {} (`{}`): {} row(s)",
                text_of(&slice["table"]["title"]),
                text_of(&slice["table"]["slug"]),
                rows
            );
        }
    }
}

fn print_changeset(cs: &ChangeSet) {
    println!(
        "ChangeSet {} [{}] ({}: {})",
        cs.id, cs.status, cs.source_kind, cs.source_reference
    );
    println!("Summary: {}", cs.summary);
    println!("Operations ({}):", cs.operations.len());
    for (idx, op) in cs.operations.iter().enumerate() {
        println!(
            "  {}. {}",
            idx,
            serde_json::to_string(op).unwrap_or_default()
        );
    }
    if !cs.clarifications.is_empty() {
        println!("Clarifications ({}):", cs.clarifications.len());
        for q in &cs.clarifications {
            println!("  - [{}] {}", q.question_id, q.prompt);
            if let ClarificationKind::AmbiguousEntity { candidates, .. } = &q.kind {
                for opt in candidates {
                    println!(
                        "      * {} — {}{}",
                        opt.entry_id,
                        opt.label,
                        opt.detail
                            .as_deref()
                            .map(|d| format!(" ({d})"))
                            .unwrap_or_default()
                    );
                }
            }
        }
    }
}

fn print_briefing(report: &serde_json::Value) {
    println!(
        "Briefing ({}, today={})",
        text_of(&report["scope"]),
        text_of(&report["today"])
    );
    for (label, key) in [
        ("Due Triggers", "due_triggers"),
        ("Context Triggers", "context_triggers"),
    ] {
        let items = report[key].as_array().cloned().unwrap_or_default();
        println!("\n{label} ({}):", items.len());
        for trig in items {
            println!(
                "  - {} [{}] {}",
                text_of(&trig["trigger_id"]),
                text_of(&trig["state"]),
                text_of(&trig["title"])
            );
        }
    }
    let drifts = report["drift_warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !drifts.is_empty() {
        println!("\nDrift Warnings ({}):", drifts.len());
        for drift in drifts {
            println!(
                "  - {} ({} day(s) silent)",
                drift["entity_title"]
                    .as_str()
                    .unwrap_or_else(|| drift["entity_id"].as_str().unwrap_or("-")),
                drift["silence_days"]
            );
        }
    }
    let stale = report["stale_entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !stale.is_empty() {
        println!("\nStale Entries ({}):", stale.len());
        for item in stale {
            println!(
                "  - {} ({}) stale since {}",
                text_of(&item["title"]),
                text_of(&item["entry_id"]),
                text_of(&item["stale_after"])
            );
        }
    }
}

fn print_analysis_response(response: &serde_json::Value) {
    if let Some(answer) = response["answer"].as_str() {
        println!("{answer}");
    } else if let Some(reason) = response["synthesis_skipped_reason"].as_str() {
        println!("(No LLM synthesis: {reason})");
        println!(
            "{}",
            serde_json::to_string_pretty(&response["raw_results"]).unwrap_or_default()
        );
    }
    if let Some(citations) = response["citations"].as_array()
        && !citations.is_empty()
    {
        println!("\nCitations:");
        for citation in citations {
            match citation["kind"].as_str() {
                Some("entry") => println!(
                    "  - [entry:{}] {} ({})",
                    text_of(&citation["id"]),
                    text_of(&citation["title"]),
                    text_of(&citation["entry_type"])
                ),
                Some("row") => println!(
                    "  - [row:{}] table={}{}",
                    text_of(&citation["id"]),
                    text_of(&citation["table"]),
                    citation["label"]
                        .as_str()
                        .map(|l| format!(" ({l})"))
                        .unwrap_or_default()
                ),
                _ => println!("  - {citation}"),
            }
        }
    }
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
            let allow_sensitive = provider["allow_sensitive"] == true;
            println!(
                "  provider {name}: {}{}{}{}",
                text_of(&provider["adapter"]),
                provider["base_url"]
                    .as_str()
                    .map(|url| format!(" at {url}"))
                    .unwrap_or_default(),
                if allow_sensitive {
                    ", allow_sensitive"
                } else {
                    ""
                },
                if has_key { ", API key stored" } else { "" }
            );
        }
    }
    let tasks = &settings["llm"]["tasks"];
    for task_val in list(&overview["catalog"]["tasks"]) {
        let Some(task) = task_val.as_str() else {
            continue;
        };
        let targets: Vec<String> = list(&tasks[task])
            .iter()
            .map(|target| {
                format!(
                    "{} / {}",
                    text_of(&target["provider"]),
                    text_of(&target["model"])
                )
            })
            .collect();
        if targets.is_empty() {
            println!("  {task} -> (not configured)");
        } else {
            println!("  {task} -> {}", targets.join(", then "));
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

    #[test]
    fn v2_subcommands_parse_cleanly() {
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "entity",
                "dossier",
                "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            ])
            .unwrap()
            .command,
            Command::Entity {
                action: EntityCommand::Dossier { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "table", "list"])
                .unwrap()
                .command,
            Command::Table {
                action: TableCommand::List { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "table",
                "insert",
                "payments",
                "--cell",
                "amount=50",
            ])
            .unwrap()
            .command,
            Command::Table {
                action: TableCommand::Insert { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "attach",
                "put",
                "receipt.pdf",
                "--mime",
                "application/pdf",
            ])
            .unwrap()
            .command,
            Command::Attach {
                action: AttachCommand::Put { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "capture",
                "--text",
                "Paid Aram $50",
                "--sensitive",
            ])
            .unwrap()
            .command,
            Command::Capture {
                sensitive: true,
                ..
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "transcribe", "voice.ogg", "--sensitive"])
                .unwrap()
                .command,
            Command::Transcribe {
                sensitive: true,
                ..
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "ask", "--sensitive", "Secret?"])
                .unwrap()
                .command,
            Command::Ask {
                sensitive: true,
                ..
            }
        ));
        let resolve = CliArgs::try_parse_from([
            "mnemosyne-cli",
            "changeset",
            "resolve",
            "chg_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--answer",
            "q1=ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        ])
        .unwrap();
        assert!(matches!(
            resolve.command,
            Command::Changeset {
                action: ChangesetCommand::Resolve { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "trigger",
                "snooze",
                "trg_01ARZ3NDEKTSV4RRFFQ69G5FAV",
                "--in",
                "30m",
            ])
            .unwrap()
            .command,
            Command::Trigger {
                action: TriggerCommand::Snooze { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "brief",
                "--scope",
                "context",
                "--entity",
                "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            ])
            .unwrap()
            .command,
            Command::Brief { .. }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "ask", "How", "much", "did", "I", "spend?"])
                .unwrap()
                .command,
            Command::Ask { .. }
        ));
        assert!(matches!(
            CliArgs::try_parse_from([
                "mnemosyne-cli",
                "analyze",
                "--preset",
                "entity_dossier_brief",
                "--entity",
                "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            ])
            .unwrap()
            .command,
            Command::Analyze { .. }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "export", "obsidian", "/tmp/vault-out"])
                .unwrap()
                .command,
            Command::Export {
                action: ExportCommand::Obsidian { .. }
            }
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["mnemosyne-cli", "export", "json", "snapshot.json"])
                .unwrap()
                .command,
            Command::Export {
                action: ExportCommand::Json { .. }
            }
        ));
    }
}
