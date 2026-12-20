mod dbn_map;
mod history;
mod ingest;
mod server;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "flowline", about = "Futures order-flow and options analytics")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Serve the analytics UI and API.
    Serve {
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Local .dbn or .dbn.zst files to replay instead of the built-in sample.
        #[arg(long = "dbn")]
        dbn: Vec<PathBuf>,
        /// Force sample data even when DATABENTO_API_KEY is set.
        #[arg(long)]
        sample: bool,
        /// Historical lookback in days, up to 7. Default 1.
        #[arg(long)]
        days: Option<u32>,
        /// Historical lookback in hours, up to 168. Overrides --days when set.
        #[arg(long)]
        hours: Option<u32>,
    },
    /// Load historical data, print a JSON snapshot, and exit.
    Historical {
        #[arg(long, default_value = "ES")]
        symbol: String,
        #[arg(long = "dbn")]
        dbn: Vec<PathBuf>,
        #[arg(long, default_value = "GLBX.MDP3")]
        dataset: String,
        #[arg(long)]
        start: Option<String>,
        #[arg(long)]
        end: Option<String>,
        #[arg(long)]
        sample: bool,
        /// Historical lookback in days, up to 7.
        #[arg(long)]
        days: Option<u32>,
        /// Historical lookback in hours, up to 168. Overrides --days when set.
        #[arg(long)]
        hours: Option<u32>,
    },
    /// Stream live or simulated ticks to stdout.
    Live {
        #[arg(long, default_value = "ES")]
        symbol: String,
        #[arg(long, default_value = "GLBX.MDP3")]
        dataset: String,
        #[arg(long)]
        sample: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("flowline=info".parse()?))
        .init();
    let cli = Cli::parse();
    match cli.command {
        Command::Serve {
            host,
            port,
            dbn,
            sample,
            days,
            hours,
        } => {
            let addr: SocketAddr = format!("{host}:{port}").parse()?;
            server::serve(addr, dbn, sample, history::lookback_from_flags(days, hours)).await
        }
        Command::Historical {
            symbol,
            dbn,
            dataset,
            start,
            end,
            sample,
            days,
            hours,
        } => {
            server::run_historical(
                symbol,
                dbn,
                dataset,
                start,
                end,
                sample,
                history::lookback_from_flags(days, hours),
            )
            .await
        }
        Command::Live {
            symbol,
            dataset,
            sample,
            limit,
        } => server::run_live(symbol, dataset, sample, limit).await,
    }
}
