use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use mnemosyne_web::{WebConfig, build_router};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne-web",
    version,
    about = "Optional web UI for mnemosyne-server: serves the app and passes its API calls through"
)]
struct WebArgs {
    /// Address to listen on.
    #[arg(long, env = "MNEMOSYNE_WEB_LISTEN", default_value = "127.0.0.1:8081")]
    listen: SocketAddr,

    /// Base URL of mnemosyne-server.
    #[arg(long, env = "MNEMOSYNE_URL", default_value = "http://127.0.0.1:8080")]
    upstream: String,

    /// Seconds one API call may take (ingestion waits for the model).
    #[arg(long, env = "MNEMOSYNE_WEB_TIMEOUT_SECONDS", default_value_t = 300)]
    timeout_seconds: u64,

    /// Largest request body passed through, in bytes.
    #[arg(long, env = "MNEMOSYNE_WEB_MAX_BODY_BYTES", default_value_t = 26 * 1024 * 1024)]
    max_body_bytes: usize,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = WebArgs::parse();
    if let Err(error) = run(args).await {
        eprintln!("mnemosyne-web error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: WebArgs) -> Result<(), Box<dyn std::error::Error>> {
    let router = build_router(WebConfig {
        upstream: args.upstream.clone(),
        request_timeout: Duration::from_secs(args.timeout_seconds),
        max_body_bytes: args.max_body_bytes,
    })?;
    let listener = TcpListener::bind(args.listen).await?;
    let bound_addr = listener.local_addr()?;
    eprintln!(
        "mnemosyne-web listening on http://{bound_addr} (API: {})",
        args.upstream
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
