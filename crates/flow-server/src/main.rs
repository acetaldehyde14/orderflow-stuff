mod cache;
mod dbn_map;
mod history;
mod ingest;
mod live_delta;
mod live_merge;
mod loader;
mod orderflow;
mod server;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use crate::cache::{cache_enabled_from_env, default_cache_dir, CacheConfig};
use crate::server::ServeOptions;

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
        #[arg(long, default_value = "127.0.0.1")]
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
        /// Enable disk cache (`--cache` or `--cache=true|false`). Default on.
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        cache: Option<bool>,
        /// Disable the on-disk Databento cache.
        #[arg(long)]
        no_cache: bool,
        /// Directory for compressed historical cache files.
        #[arg(long, env = "FLOWLINE_CACHE_DIR")]
        cache_dir: Option<PathBuf>,
        /// TTL in seconds for today's partial/intraday cache chunk.
        #[arg(long, env = "FLOWLINE_CACHE_TTL_SECS", default_value_t = 300)]
        cache_ttl_secs: u64,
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
            cache,
            no_cache,
            cache_dir,
            cache_ttl_secs,
        } => {
            let addr: SocketAddr = format!("{host}:{port}").parse()?;
            let enabled = if no_cache {
                false
            } else if let Some(flag) = cache {
                flag
            } else {
                cache_enabled_from_env().unwrap_or(true)
            };
            server::serve(
                addr,
                ServeOptions {
                    dbn,
                    force_sample: sample,
                    lookback: history::lookback_from_flags(days, hours),
                    cache: CacheConfig {
                        enabled,
                        dir: cache_dir.unwrap_or_else(default_cache_dir),
                        ttl_secs: cache_ttl_secs,
                    },
                },
            )
            .await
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
