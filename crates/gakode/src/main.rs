use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod attach;
mod client_ops;
mod daemon;
mod doctor;
mod login;
mod start;
mod views;

#[derive(Parser)]
#[command(name = "gakode", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon in the foreground.
    Daemon,
    /// Reload settings and model registry of a running daemon.
    Reload,
    /// Stop a running daemon.
    Stop {
        #[arg(long)]
        force: bool,
    },
    /// Report whether a daemon is running.
    Status,
    /// Log in to a provider.
    Login {
        #[command(subcommand)]
        provider: LoginProvider,
    },
    /// Check accounts, the Claude program and project starts.
    Doctor {
        #[arg(long)]
        probe: bool,
    },
    /// Run the Claude Code MCP bridge on SOCKET (used by the Claude engine).
    McpBridge { socket: PathBuf },
}

#[derive(Subcommand)]
enum LoginProvider {
    Copilot,
    Anthropic,
    Claude,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("GAKODE_LOG").unwrap_or_default(),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(cli))
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        None => attach::attach().await,
        Some(Command::Daemon) => daemon::run_daemon().await,
        Some(Command::Reload) => client_ops::reload().await,
        Some(Command::Stop { force }) => client_ops::stop(force).await,
        Some(Command::Status) => client_ops::status().await,
        Some(Command::Login { provider }) => login::run(provider).await,
        Some(Command::Doctor { probe }) => doctor::run(probe).await,
        Some(Command::McpBridge { socket }) => {
            gakode_claude::run_bridge(&socket).await?;
            Ok(())
        }
    }
}
