use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use mnemosyne_server::{
    MnemosyneService, ServiceOptions, build_router, run_conflict_checker, run_ingest_worker,
    run_reminder_scheduler,
};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne-server",
    version,
    about = "Always-on memory and knowledge-sharing service (REST + MCP over HTTP)",
    long_about = "Always-on memory and knowledge-sharing service (REST + MCP over HTTP).\n\n\
        All configuration lives in the state directory and changes through the admin API \
        (web UI, REST `/v1/admin`, MCP `administer`). On first start the server creates an \
        admin and writes its token to `<state-dir>/admin.token`."
)]
struct ServerArgs {
    /// Directory for all state: databases, space repositories, master key.
    #[arg(long, env = "MNEMOSYNE_STATE_DIR")]
    state_dir: PathBuf,

    /// Address to listen on.
    #[arg(long, env = "MNEMOSYNE_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,

    #[command(subcommand)]
    command: Option<ServerCommand>,
}

#[derive(Debug, Subcommand)]
enum ServerCommand {
    /// Write a new admin token to `<state-dir>/admin.token`, creating an admin
    /// if none is left. Stop the server first.
    ResetAdminToken,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = ServerArgs::parse();
    if let Err(error) = run(args).await {
        eprintln!("mnemosyne-server error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: ServerArgs) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(ServerCommand::ResetAdminToken) = args.command {
        let path = MnemosyneService::reset_admin_token(&args.state_dir).await?;
        eprintln!("wrote a new admin token to {}", path.display());
        return Ok(());
    }

    let (service, admin_token) =
        MnemosyneService::open(&args.state_dir, ServiceOptions::default()).await?;
    if let Some(path) = admin_token {
        eprintln!(
            "first start: created the `admin` user; its token is in {}",
            path.display()
        );
    }
    let service = Arc::new(service);
    // Ingest runs in the background: one job at a time, oldest first.
    tokio::spawn(run_ingest_worker(service.clone()));
    // Entries people write are checked for conflicts after they are saved.
    tokio::spawn(run_conflict_checker(service.clone()));
    if service.reminder_tick_period().is_some() {
        tokio::spawn(run_reminder_scheduler(service.clone()));
    }
    let router = build_router(service);

    let listener = TcpListener::bind(args.listen).await?;
    let bound_addr = listener.local_addr()?;
    eprintln!(
        "mnemosyne-server listening on http://{bound_addr} (state: {})",
        args.state_dir.display()
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
