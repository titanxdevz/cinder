use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "cinder",
    version,
    about = "Fast, low-memory Lavalink v4-compatible audio server in Rust."
)]
struct Cli {
    /// Path to cinder.toml configuration file
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the Cinder Lavalink v4 server (default)
    Serve,
    /// Run built-in memory, startup, and frame-pacing benchmarks
    Bench {
        /// Number of simulated concurrent player actors
        #[arg(short, long, default_value_t = 100)]
        players: usize,
        /// Duration in milliseconds for frame jitter sampling
        #[arg(short, long, default_value_t = 500)]
        duration_ms: u64,
    },
    /// Run environment, binary, DNS, and config diagnostics
    Doctor,
    /// Print server version info
    Version,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("cinder=info,warn")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let cfg = cinder::config::Config::load(cli.config.as_deref())?;

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => {
            cinder::api::serve_with_path(cfg, cli.config).await?;
        }
        Commands::Bench {
            players,
            duration_ms,
        } => {
            cinder::bench::run(players, duration_ms).await?;
        }
        Commands::Doctor => {
            cinder::doctor::run(&cfg).await?;
        }
        Commands::Version => {
            println!("cinder {} (Lavalink API v4)", env!("CARGO_PKG_VERSION"));
        }
    }

    Ok(())
}
