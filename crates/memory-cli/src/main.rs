use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Parser, Subcommand};
use memory_cli::{
    CliError, CliReviewDecision, CliReviewInboxRequest, CliSearchRequest, CliWriteInboxRequest,
    MemoryRestClient,
};
use memory_core::{ClaimAttribution, SpaceId};

#[derive(Debug, Parser)]
#[command(
    name = "memory-cli",
    version,
    about = "Command-line client for the memory service REST API"
)]
struct CliArgs {
    /// Base URL of the memory-server instance.
    #[arg(
        long,
        env = "MEMORY_URL",
        default_value = "http://127.0.0.1:8080",
        global = true
    )]
    url: String,

    /// Raw bearer token (prefer MEMORY_TOKEN or --token-file to avoid process-list exposure).
    #[arg(long, env = "MEMORY_TOKEN", global = true)]
    token: Option<String>,

    /// Path to a file containing the raw bearer token.
    #[arg(long, env = "MEMORY_TOKEN_FILE", global = true)]
    token_file: Option<PathBuf>,

    /// Print raw JSON responses instead of formatted human text.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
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
        #[arg(long)]
        limit: Option<usize>,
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
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Debug, Subcommand)]
enum InboxCommand {
    /// List pending inbox items in a space.
    List { space: SpaceId },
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
        "missing authentication token (provide --token, --token-file, or MEMORY_TOKEN)".to_owned(),
    ))
}

async fn execute(args: CliArgs) -> Result<(), CliError> {
    let bearer_token = resolve_token(&args)?;
    let client = MemoryRestClient::new(&args.url, bearer_token)?;
    let output_json = args.json;

    match args.command {
        Command::Search {
            query,
            spaces,
            entry_types,
            include_inbox,
            include_archived,
            limit,
        } => {
            let response = client
                .search(&CliSearchRequest {
                    query,
                    spaces,
                    entry_types,
                    include_inbox,
                    include_archived,
                    as_of_date: None,
                    limit,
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
                        extra: BTreeMap::new(),
                    },
                )
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                println!(
                    "Queued in `{}` at `{}` (status={}, attribution={}, target=`{}`)",
                    response.space_id,
                    response.inbox_path,
                    response.status,
                    response.attribution,
                    response.target_path
                );
            }
        }
        Command::Inbox { action } => match action {
            InboxCommand::List { space } => {
                let response = client.list_inbox(&space).await?;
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
                    }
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
            limit,
        } => {
            let response = client
                .list_commitments(&spaces, include_inbox, include_archived, limit)
                .await?;
            if output_json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if response.commitments.is_empty() {
                println!("No commitments found.");
            } else {
                for commitment in &response.commitments {
                    let title = commitment.title.as_deref().unwrap_or("(untitled)");
                    let due_label = commitment
                        .due
                        .map(|date| format!("due {date}"))
                        .unwrap_or_else(|| "no due date".to_owned());
                    println!(
                        "[{space}:{path}] ({due_label}, {status}) {title}",
                        space = commitment.space_id,
                        path = commitment.path,
                        status = commitment.status,
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_subcommands_parse_cleanly() {
        let search = CliArgs::try_parse_from([
            "memory-cli",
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
            "memory-cli",
            "--token-file",
            "/run/secrets/memory-token",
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
            "memory-cli",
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
    }
}
