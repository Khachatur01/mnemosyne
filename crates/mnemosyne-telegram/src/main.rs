use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use mnemosyne_telegram::{Bot, BotState, HttpTelegram, push_router};
use tokio::net::TcpListener;

const POLL_TIMEOUT_SECONDS: u64 = 30;
/// The long poll while some chat waits for a message to be read.
const PENDING_POLL_SECONDS: u64 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne-telegram",
    version,
    about = "Telegram bot for mnemosyne-server: capture, review and reminders in a chat"
)]
struct BotArgs {
    /// Base URL of mnemosyne-server.
    #[arg(long, env = "MNEMOSYNE_URL", default_value = "http://127.0.0.1:8080")]
    url: String,

    /// Where the service posts reminders (point a webhook channel at
    /// `http://<this address>/reminders`).
    #[arg(
        long,
        env = "MNEMOSYNE_TELEGRAM_LISTEN",
        default_value = "127.0.0.1:8082"
    )]
    listen: SocketAddr,

    /// File holding the Telegram bot token (from @BotFather).
    #[arg(long, env = "MNEMOSYNE_TELEGRAM_BOT_TOKEN_FILE")]
    bot_token_file: PathBuf,

    /// File holding the secret the service sends as its webhook bearer token.
    #[arg(long, env = "MNEMOSYNE_TELEGRAM_PUSH_SECRET_FILE")]
    push_secret_file: PathBuf,

    /// Where the bot keeps its links (readable by this user only).
    #[arg(
        long,
        env = "MNEMOSYNE_TELEGRAM_STATE_FILE",
        default_value = "mnemosyne-telegram.json"
    )]
    state_file: PathBuf,

    /// Base URL of the Telegram Bot API.
    #[arg(
        long,
        env = "MNEMOSYNE_TELEGRAM_API_URL",
        default_value = "https://api.telegram.org"
    )]
    telegram_api_url: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = BotArgs::parse();
    if let Err(error) = run(args).await {
        eprintln!("mnemosyne-telegram error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn read_secret(path: &Path, what: &str) -> Result<String, String> {
    let secret = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read the {what} `{}`: {error}", path.display()))?;
    let secret = secret.trim().to_owned();
    if secret.is_empty() {
        return Err(format!("the {what} `{}` is empty", path.display()));
    }
    Ok(secret)
}

async fn run(args: BotArgs) -> Result<(), Box<dyn std::error::Error>> {
    let bot_token = read_secret(&args.bot_token_file, "bot token file")?;
    let push_secret = read_secret(&args.push_secret_file, "push secret file")?;
    let telegram = Arc::new(HttpTelegram::new(&args.telegram_api_url, &bot_token)?);
    let state = Arc::new(BotState::open(&args.state_file)?);
    let bot = Arc::new(Bot::new(telegram, state, args.url.clone()));

    let listener = TcpListener::bind(args.listen).await?;
    eprintln!(
        "mnemosyne-telegram: reminders at http://{}/reminders, service at {}",
        listener.local_addr()?,
        args.url
    );
    let push_server = axum::serve(listener, push_router(bot.clone(), push_secret));
    tokio::spawn(async move {
        if let Err(error) = push_server.await {
            eprintln!("mnemosyne-telegram: reminder endpoint stopped: {error}");
        }
    });

    let polling = async {
        loop {
            // While a message is being read, poll briefly to answer soon after.
            let timeout = if bot.waits_for_ingests() {
                PENDING_POLL_SECONDS
            } else {
                POLL_TIMEOUT_SECONDS
            };
            if let Err(error) = bot.poll_once(timeout).await {
                eprintln!("mnemosyne-telegram: {error}");
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    };
    tokio::select! {
        () = polling => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
