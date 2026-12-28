use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use mnemosyne_telegram::{
    Bot, BotState, HttpTelegram, TelegramApi, TelegramConnector, manage_router, push_router,
};
use tokio::net::TcpListener;

const POLL_TIMEOUT_SECONDS: u64 = 30;
/// The long poll while some chat waits for a message to be read.
const PENDING_POLL_SECONDS: u64 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(5);
/// How often a bot without a Telegram token looks again.
const IDLE_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne-telegram",
    version,
    about = "Telegram bot for mnemosyne-server, with its own page and API"
)]
struct BotArgs {
    /// Base URL of mnemosyne-server.
    #[arg(long, env = "MNEMOSYNE_URL", default_value = "http://127.0.0.1:8080")]
    url: String,

    /// Where the bot serves its page, its API and the attention endpoint.
    #[arg(
        long,
        env = "MNEMOSYNE_TELEGRAM_LISTEN",
        default_value = "127.0.0.1:8082"
    )]
    listen: SocketAddr,

    /// The attention endpoint as the service reaches it (default:
    /// `http://<listen>/attention`).
    #[arg(long, env = "MNEMOSYNE_TELEGRAM_PUSH_URL")]
    push_url: Option<String>,

    /// Where the bot keeps its state and the key that seals its secrets
    /// (readable by this user only).
    #[arg(
        long,
        env = "MNEMOSYNE_TELEGRAM_STATE_DIR",
        default_value = "mnemosyne-telegram"
    )]
    state_dir: PathBuf,

    /// A Telegram token to take over when the bot has none yet (it is
    /// otherwise set on the bot's page).
    #[arg(long, env = "MNEMOSYNE_TELEGRAM_BOT_TOKEN_FILE")]
    bot_token_file: Option<PathBuf>,

    /// A push secret to take over when the bot has none yet, so a webhook
    /// channel set up with it keeps working.
    #[arg(long, env = "MNEMOSYNE_TELEGRAM_PUSH_SECRET_FILE")]
    push_secret_file: Option<PathBuf>,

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

fn read_secret(path: Option<&Path>, what: &str) -> Result<Option<String>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    let secret = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read the {what} `{}`: {error}", path.display()))?;
    let secret = secret.trim().to_owned();
    Ok((!secret.is_empty()).then_some(secret))
}

async fn run(args: BotArgs) -> Result<(), Box<dyn std::error::Error>> {
    let state = Arc::new(BotState::open(&args.state_dir)?);
    state.import(
        read_secret(args.bot_token_file.as_deref(), "bot token file")?.as_deref(),
        read_secret(args.push_secret_file.as_deref(), "push secret file")?.as_deref(),
    )?;
    let api_url = args.telegram_api_url.clone();
    let connect: TelegramConnector = Arc::new(move |token: &str| {
        Ok(Arc::new(HttpTelegram::new(&api_url, token)?) as Arc<dyn TelegramApi>)
    });
    let bot = Arc::new(Bot::new(connect, state, args.url.clone())?);

    let listener = TcpListener::bind(args.listen).await?;
    let address = listener.local_addr()?;
    let push_url = args.push_url.clone().unwrap_or_else(|| {
        let host = if address.ip().is_unspecified() {
            "127.0.0.1".to_owned()
        } else {
            address.ip().to_string()
        };
        format!("http://{host}:{}/attention", address.port())
    });
    eprintln!(
        "mnemosyne-telegram: page at http://{address}/, attention at {push_url}, service at {}",
        args.url
    );
    let app = manage_router(bot.clone(), push_url).merge(push_router(bot.clone()));
    let server = axum::serve(listener, app);
    tokio::spawn(async move {
        if let Err(error) = server.await {
            eprintln!("mnemosyne-telegram: the page and attention endpoint stopped: {error}");
        }
    });

    let polling = async {
        loop {
            if !bot.has_telegram() {
                tokio::time::sleep(IDLE_DELAY).await;
                continue;
            }
            // While a message is being read, poll briefly to answer soon after.
            let timeout = if bot.waits_for_captures() {
                PENDING_POLL_SECONDS
            } else {
                POLL_TIMEOUT_SECONDS
            };
            match bot.poll_once(timeout).await {
                Ok(_) => bot.note_poll_error(None),
                Err(error) => {
                    eprintln!("mnemosyne-telegram: {error}");
                    bot.note_poll_error(Some(error.to_string()));
                    tokio::time::sleep(RETRY_DELAY).await;
                }
            }
        }
    };
    tokio::select! {
        () = polling => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
