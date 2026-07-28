//! `hunter-agent`: probe-side daemon that runs configured probes in a
//! loop and reports results (with EC2 instance metadata) to a collector.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use clap::Parser;
use common::Target;
use eyre::WrapErr as _;
use serde::Deserialize;
use tracing::{info, warn};

/// Probe agent running on hunting instances.
#[derive(Debug, Parser)]
#[command(name = "hunter-agent", version, about)]
struct Cli {
    /// Collector address to report results to (`host:port`).
    #[arg(long)]
    collector: Option<SocketAddr>,
    /// Bearer token presented on collector uploads.
    #[arg(long, env = "HUNTER_COLLECTOR_TOKEN")]
    collector_token: Option<String>,
    /// Wave label attached to every reported record.
    #[arg(long, default_value = "")]
    wave: String,
    /// Path to the targets TOML file.
    #[arg(long, default_value = "/opt/hunter/targets.toml")]
    targets: PathBuf,
    /// Seconds to sleep between probe rounds.
    #[arg(long, default_value_t = 60)]
    interval_secs: u64,
    /// Run a single probe round and exit.
    #[arg(long)]
    once: bool,
}

/// Targets file schema: a `[[targets]]` array.
#[derive(Debug, Deserialize)]
struct TargetsFile {
    /// Probe targets.
    #[serde(default)]
    targets: Vec<Target>,
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let cli = Cli::parse();

    let file: TargetsFile = config::Config::builder()
        .add_source(config::File::from(cli.targets.as_path()))
        .build()
        .wrap_err_with(|| format!("failed to read {}", cli.targets.display()))?
        .try_deserialize()
        .wrap_err("invalid targets file")?;
    eyre::ensure!(!file.targets.is_empty(), "no targets configured");

    let mut source = collect::imds::source_meta().await;
    if !cli.wave.is_empty() {
        source.wave = Some(cli.wave.clone());
    }
    info!(
        targets = file.targets.len(),
        collector = ?cli.collector,
        wave = %cli.wave,
        "agent starting"
    );

    loop {
        let records = probe::probe_all(&file.targets, &source).await;
        info!(records = records.len(), "probe round finished");
        if let Some(collector) = cli.collector {
            if records.is_empty() {
                warn!("no records to upload this round");
            } else {
                match collect::upload_results(collector, &records, cli.collector_token.as_deref())
                    .await
                {
                    Ok(()) => info!(count = records.len(), "results uploaded"),
                    Err(e) => warn!(error = %e, "upload failed; will retry next round"),
                }
            }
        } else {
            for record in &records {
                info!(
                    target = %record.target,
                    probe = %record.probe,
                    p50_ns = record.summary.p50_ns,
                    p99_ns = record.summary.p99_ns,
                    "result (no collector configured)"
                );
            }
        }
        if cli.once {
            break;
        }
        tokio::time::sleep(Duration::from_secs(cli.interval_secs)).await;
    }
    Ok(())
}
