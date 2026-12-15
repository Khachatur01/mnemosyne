use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use memory_server::{MemoryService, ServerConfig, build_router, run_reminder_scheduler};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "memory-server",
    version,
    about = "Always-on memory and knowledge-sharing service (REST + MCP over HTTP)"
)]
struct ServerArgs {
    /// Path to the TOML configuration file.
    #[arg(short, long, env = "MEMORY_CONFIG")]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = ServerArgs::parse();
    if let Err(error) = run(args).await {
        eprintln!("memory-server error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: ServerArgs) -> Result<(), Box<dyn std::error::Error>> {
    let config = ServerConfig::load_from_path(&args.config)?;
    let listen_addr = config.listen_addr;
    let service = Arc::new(MemoryService::from_config(&config).await?);
    if let Some(period) = service.reminder_tick_period() {
        eprintln!("reminder scheduler: every {} s", period.as_secs());
        tokio::spawn(run_reminder_scheduler(service.clone()));
    }
    let router = build_router(service);

    let listener = TcpListener::bind(listen_addr).await?;
    let bound_addr = listener.local_addr()?;
    eprintln!("memory-server listening on http://{bound_addr}");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
