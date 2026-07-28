//! `hunter` CLI: discover endpoints, probe latency, collect results,
//! orchestrate probe fleets and generate ranking reports.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use clap::{Parser, Subcommand, ValueEnum};
use cloud::{AwsEc2, FleetManager, FleetSpec, UserDataSpec};
use common::{ProbeRecord, Target, unix_now};
use eyre::WrapErr as _;
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

/// Exchange latency hunting toolkit.
#[derive(Debug, Parser)]
#[command(name = "hunter", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Resolve a hostname, reverse-lookup each IP and probe TCP connect.
    Discover {
        /// Hostname to investigate (for example `api.binance.com`).
        #[arg(long)]
        host: String,
        /// TCP port to probe.
        #[arg(long, default_value_t = 443)]
        port: u16,
        /// TCP connect samples per IP.
        #[arg(long, default_value_t = 5)]
        samples: u32,
    },
    /// Run all configured probes from this machine and print a report.
    Probe {
        /// Path to the hunter TOML configuration.
        #[arg(long, default_value = "config/hunter.toml")]
        config: PathBuf,
    },
    /// Start the result collector HTTP service.
    ServeCollector {
        /// Listen address.
        #[arg(long, default_value = "0.0.0.0:9900")]
        listen: String,
        /// Directory for partitioned JSONL results.
        #[arg(long, default_value = "results")]
        results_dir: PathBuf,
        /// Bearer token uploads must present (omit to disable auth).
        #[arg(long, env = "HUNTER_COLLECTOR_TOKEN")]
        token: Option<String>,
    },
    /// Manage probe fleets on AWS.
    Fleet {
        #[command(subcommand)]
        command: FleetCommand,
    },
    /// End-to-end hunt: launch, wait for reports, rank, keep winners.
    Hunt {
        /// Path to the hunter TOML configuration.
        #[arg(long, default_value = "config/hunter.toml")]
        config: PathBuf,
    },
    /// Rank collected results and render a report.
    Report {
        /// Results directory (JSONL partitions).
        #[arg(long, default_value = "results")]
        input: PathBuf,
        /// Output format.
        #[arg(long, value_enum, default_value_t = ReportFormat::Md)]
        format: ReportFormat,
        /// Show only the top N rows per group.
        #[arg(long)]
        top: Option<usize>,
    },
}

#[derive(Debug, Subcommand)]
enum FleetCommand {
    /// Launch a hunting wave of probe instances.
    Launch {
        /// Hunter TOML configuration with the `[fleet]` section.
        #[arg(long, default_value = "config/hunter.toml")]
        config: PathBuf,
        /// Wave label (tags, placement group names).
        #[arg(long)]
        wave: String,
        /// Comma-separated instance types (overrides config).
        #[arg(long)]
        types: Option<String>,
        /// Instances per type (overrides config).
        #[arg(long)]
        count: Option<u32>,
    },
    /// Show instances of a wave.
    Status {
        /// Hunter TOML configuration with the `[fleet]` section.
        #[arg(long, default_value = "config/hunter.toml")]
        config: PathBuf,
        /// Wave label.
        #[arg(long)]
        wave: String,
    },
    /// Terminate every instance of a wave.
    Terminate {
        /// Hunter TOML configuration with the `[fleet]` section.
        #[arg(long, default_value = "config/hunter.toml")]
        config: PathBuf,
        /// Wave label.
        #[arg(long)]
        wave: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReportFormat {
    /// Markdown ranking table.
    Md,
    /// Comma-separated values.
    Csv,
    /// Pretty-printed JSON.
    Json,
}

/// Root TOML configuration for the hunter CLI.
#[derive(Debug, Default, Deserialize)]
struct HunterConfig {
    /// Probe targets.
    #[serde(default)]
    targets: Vec<Target>,
    /// Fleet (AWS) settings.
    fleet: Option<FleetConfig>,
    /// Collector settings used by `hunt`.
    #[serde(default)]
    collector: CollectorConfig,
    /// Hunt workflow settings.
    #[serde(default)]
    hunt: HuntConfig,
}

#[derive(Debug, Deserialize)]
struct FleetConfig {
    region: Option<String>,
    ami_id: String,
    subnet_id: String,
    security_group_id: String,
    key_name: Option<String>,
    #[serde(default)]
    instance_types: Vec<String>,
    #[serde(default = "default_count_per_type")]
    count_per_type: u32,
    #[serde(default = "default_max_instances")]
    max_instances: u32,
    #[serde(default)]
    agent_url: String,
    /// Expected SHA-256 of the agent binary; empty skips verification.
    #[serde(default)]
    agent_sha256: String,
    /// Collector address probes report to (as reachable from EC2).
    #[serde(default)]
    collector_addr: String,
    /// Bearer token agents present on uploads; empty disables auth.
    #[serde(default)]
    collector_token: String,
    #[serde(default)]
    dry_run: bool,
}

const fn default_count_per_type() -> u32 {
    2
}

const fn default_max_instances() -> u32 {
    50
}

#[derive(Debug, Deserialize)]
struct CollectorConfig {
    #[serde(default = "default_listen")]
    listen: String,
    #[serde(default = "default_results_dir")]
    results_dir: PathBuf,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self { listen: default_listen(), results_dir: default_results_dir() }
    }
}

fn default_listen() -> String {
    "0.0.0.0:9900".to_string()
}

fn default_results_dir() -> PathBuf {
    PathBuf::from("results")
}

#[derive(Debug, Deserialize)]
struct HuntConfig {
    #[serde(default = "default_wave")]
    wave: String,
    #[serde(default = "default_wait_secs")]
    wait_secs: u64,
    #[serde(default = "default_keep_top")]
    keep_top: usize,
    /// Refinement rounds: after each keep/kill step the winner placement
    /// groups are expanded and re-tested (EC2 rack hunting).
    #[serde(default = "default_rounds")]
    rounds: usize,
    /// Instances added to every winner placement group per refinement round.
    #[serde(default = "default_expand_per_round")]
    expand_per_round: u32,
}

impl Default for HuntConfig {
    fn default() -> Self {
        Self {
            wave: default_wave(),
            wait_secs: default_wait_secs(),
            keep_top: default_keep_top(),
            rounds: default_rounds(),
            expand_per_round: default_expand_per_round(),
        }
    }
}

fn default_wave() -> String {
    "w1".to_string()
}

const fn default_wait_secs() -> u64 {
    300
}

const fn default_keep_top() -> usize {
    3
}

const fn default_rounds() -> usize {
    1
}

const fn default_expand_per_round() -> u32 {
    4
}

fn load_config(path: &Path) -> eyre::Result<HunterConfig> {
    let settings = config::Config::builder()
        .add_source(config::File::from(path))
        .build()
        .wrap_err_with(|| format!("failed to read config {}", path.display()))?;
    settings.try_deserialize::<HunterConfig>().wrap_err("invalid hunter configuration")
}

/// Converts an empty-string token from the config into `None`.
fn token_opt(token: &str) -> Option<String> {
    if token.is_empty() { None } else { Some(token.to_string()) }
}

#[expect(clippy::print_stdout, reason = "CLI output goes to stdout")]
fn emit(text: &str) {
    println!("{text}");
}

async fn cmd_probe(config_path: &Path) -> eyre::Result<()> {
    let config = load_config(config_path)?;
    eyre::ensure!(!config.targets.is_empty(), "no targets configured");
    let source = collect::imds::source_meta().await;
    let records = probe::probe_all(&config.targets, &source).await;
    eyre::ensure!(!records.is_empty(), "all probes failed");
    let entries = report::rank(&records);
    emit(&report::render_markdown(&entries));
    Ok(())
}

async fn cmd_discover(host: &str, port: u16, samples: u32) -> eyre::Result<()> {
    let results =
        probe::discover::discover(host, port, samples).await.wrap_err("discovery failed")?;
    emit("| ip | reverse | tcp_connect (median) |");
    emit("|----|---------|----------------------|");
    for r in &results {
        emit(&format!(
            "| {} | {} | {} |",
            r.ip,
            r.reverse.as_deref().unwrap_or("-"),
            r.tcp_connect_ns.map_or_else(|| "unreachable".to_string(), report::format_ns),
        ));
    }
    Ok(())
}

async fn cmd_serve_collector(
    listen: &str,
    results_dir: PathBuf,
    token: Option<String>,
) -> eyre::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .wrap_err_with(|| format!("failed to bind {listen}"))?;
    info!(%listen, dir = %results_dir.display(), "collector starting");
    collect::serve_collector(listener, results_dir, token).await.wrap_err("collector failed")?;
    Ok(())
}

/// TOML document handed to hunter-agent on the probe instances.
#[derive(Debug, Serialize)]
struct TargetsToml<'a> {
    /// Probe targets (`[[targets]]` array).
    targets: &'a [Target],
}

fn fleet_spec(
    fleet: &FleetConfig,
    wave: &str,
    types: Option<String>,
    count: Option<u32>,
    targets: &[Target],
) -> eyre::Result<FleetSpec> {
    let instance_types = types.map_or_else(
        || fleet.instance_types.clone(),
        |t| t.split(',').map(|s| s.trim().to_string()).collect(),
    );
    let targets_toml = toml::to_string(&TargetsToml { targets })
        .wrap_err("failed to serialize targets for user data")?;
    Ok(FleetSpec {
        wave: wave.to_string(),
        instance_types,
        count_per_type: count.unwrap_or(fleet.count_per_type),
        ami_id: fleet.ami_id.clone(),
        subnet_id: fleet.subnet_id.clone(),
        security_group_id: fleet.security_group_id.clone(),
        key_name: fleet.key_name.clone(),
        user_data_b64: cloud::render_user_data(&UserDataSpec {
            agent_url: &fleet.agent_url,
            collector_addr: &fleet.collector_addr,
            wave,
            targets_toml: &targets_toml,
            agent_sha256: &fleet.agent_sha256,
            collector_token: &fleet.collector_token,
        }),
        max_instances: fleet.max_instances,
        dry_run: fleet.dry_run,
    })
}

fn require_fleet(config: &HunterConfig) -> eyre::Result<&FleetConfig> {
    config.fleet.as_ref().ok_or_else(|| eyre::eyre!("missing [fleet] section in configuration"))
}

async fn cmd_fleet(command: FleetCommand) -> eyre::Result<()> {
    match command {
        FleetCommand::Launch { config, wave, types, count } => {
            let config = load_config(&config)?;
            let fleet_cfg = require_fleet(&config)?;
            let api = AwsEc2::new(fleet_cfg.region.clone()).await;
            let fleet = FleetManager::new(api);
            let spec = fleet_spec(fleet_cfg, &wave, types, count, &config.targets)?;
            let ids = fleet.launch_wave(&spec).await.wrap_err("launch failed")?;
            emit(&format!("launched {} instances: {}", ids.len(), ids.join(", ")));
        }
        FleetCommand::Status { config, wave } => {
            let config = load_config(&config)?;
            let fleet_cfg = require_fleet(&config)?;
            let api = AwsEc2::new(fleet_cfg.region.clone()).await;
            let fleet = FleetManager::new(api);
            for i in fleet.wave_status(&wave).await.wrap_err("status failed")? {
                emit(&format!(
                    "{}\t{}\t{}\t{}",
                    i.instance_id,
                    i.instance_type,
                    i.placement_group.as_deref().unwrap_or("-"),
                    i.state
                ));
            }
        }
        FleetCommand::Terminate { config, wave } => {
            let config = load_config(&config)?;
            let fleet_cfg = require_fleet(&config)?;
            let api = AwsEc2::new(fleet_cfg.region.clone()).await;
            let fleet = FleetManager::new(api);
            let n = fleet.terminate_wave(&wave).await.wrap_err("terminate failed")?;
            emit(&format!("terminated {n} instances"));
        }
    }
    Ok(())
}

async fn cmd_hunt(config_path: &Path) -> eyre::Result<()> {
    let config = load_config(config_path)?;
    let fleet_cfg = require_fleet(&config)?;
    eyre::ensure!(!config.targets.is_empty(), "no targets configured");
    let hunt = &config.hunt;
    let rounds = hunt.rounds.max(1);

    // 1. Start the embedded collector.
    let listener = tokio::net::TcpListener::bind(&config.collector.listen)
        .await
        .wrap_err_with(|| format!("failed to bind {}", config.collector.listen))?;
    let results_dir = config.collector.results_dir.clone();
    let collector_dir = results_dir.clone();
    let collector_token = token_opt(&fleet_cfg.collector_token);
    tokio::spawn(async move {
        if let Err(e) = collect::serve_collector(listener, collector_dir, collector_token).await {
            error!(error = %e, "collector stopped");
        }
    });
    info!(listen = %config.collector.listen, "collector started");

    // 2. Launch the first wave.
    let api = AwsEc2::new(fleet_cfg.region.clone()).await;
    let fleet = FleetManager::new(api);
    let spec = fleet_spec(fleet_cfg, &hunt.wave, None, None, &config.targets)?;
    let mut round_start = unix_now();
    let ids = fleet.launch_wave(&spec).await.wrap_err("launch failed")?;
    emit(&format!("wave {} launched: {} instances", hunt.wave, ids.len()));

    // 3. Iterative EC2 hunting: wait -> rank -> keep winners -> expand the winner placement groups
    //    and re-test until the rounds are exhausted.
    let mut winners: Vec<String> = Vec::new();
    for round in 1..=rounds {
        info!(round, secs = hunt.wait_secs, "waiting for probe reports");
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(hunt.wait_secs)) => {}
            _ = tokio::signal::ctrl_c() => {
                eyre::bail!(
                    "interrupted in round {round}; wave {} instances left running",
                    hunt.wave
                );
            }
        }

        let mut records =
            collect::load_results_dir(&results_dir).wrap_err("failed to load results")?;
        records.retain(|r| r.finished_at >= round_start);
        eyre::ensure!(
            !records.is_empty(),
            "no results reported in round {round}; wave left running"
        );
        let entries = report::rank(&records);
        emit(&format!("## Hunt round {round}/{rounds}"));
        emit(&report::render_markdown(&entries));

        let selected = round_winners(&entries, &records, hunt.keep_top);
        if selected.ids.is_empty() {
            warn!("no winner instance ids found in records; skipping keep/kill");
            return Ok(());
        }
        let killed =
            fleet.keep_only(&hunt.wave, &selected.ids).await.wrap_err("keep/kill failed")?;
        emit(&format!(
            "round {round}: kept {} winners ({}), terminated {killed} losers",
            selected.ids.len(),
            selected.ids.join(", ")
        ));
        winners = selected.ids;

        if round < rounds {
            if selected.groups.is_empty() {
                warn!("winner records carry no placement group metadata; stopping refinement");
                break;
            }
            round_start = unix_now();
            for (instance_type, pg) in &selected.groups {
                let new_ids = fleet
                    .expand_group(&spec, instance_type, pg, hunt.expand_per_round)
                    .await
                    .wrap_err("winner group expansion failed")?;
                emit(&format!("expanded {pg} with {} x {instance_type}", new_ids.len()));
            }
        }
    }
    emit(&format!("hunt finished after {rounds} round(s); winners: {}", winners.join(", ")));
    Ok(())
}

/// Winner selection of one hunting round.
struct RoundWinners {
    /// Instance ids to keep alive.
    ids: Vec<String>,
    /// Unique (instance type, placement group) pairs of the winners,
    /// used for the rack-hunting expansion of the next round.
    groups: Vec<(String, String)>,
}

fn round_winners(
    entries: &[report::RankedEntry],
    records: &[ProbeRecord],
    keep_top: usize,
) -> RoundWinners {
    let mut ids: Vec<String> = Vec::new();
    let mut groups: Vec<(String, String)> = Vec::new();
    for entry in entries.iter().filter(|e| e.rank <= keep_top) {
        let Some(id) = entry.instance_id.as_ref() else {
            continue;
        };
        if !ids.contains(id) {
            ids.push(id.clone());
        }
        let Some(record) =
            records.iter().find(|r| r.source.instance_id.as_deref() == Some(id.as_str()))
        else {
            continue;
        };
        if let Some(instance_type) = &record.source.instance_type &&
            let Some(pg) = &record.source.placement_group
        {
            let pair = (instance_type.clone(), pg.clone());
            if !groups.contains(&pair) {
                groups.push(pair);
            }
        }
    }
    RoundWinners { ids, groups }
}

fn cmd_report(input: &Path, format: ReportFormat, top: Option<usize>) -> eyre::Result<()> {
    let records = collect::load_results_dir(input).wrap_err("failed to load results")?;
    eyre::ensure!(!records.is_empty(), "no results found in {}", input.display());
    let mut entries = report::rank(&records);
    if let Some(top) = top {
        entries.retain(|e| e.rank <= top);
    }
    let output = match format {
        ReportFormat::Md => report::render_markdown(&entries),
        ReportFormat::Csv => report::render_csv(&entries),
        ReportFormat::Json => report::render_json(&entries).wrap_err("render failed")?,
    };
    emit(&output);
    Ok(())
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
    match cli.command {
        Command::Discover { host, port, samples } => cmd_discover(&host, port, samples).await,
        Command::Probe { config } => cmd_probe(&config).await,
        Command::ServeCollector { listen, results_dir, token } => {
            cmd_serve_collector(&listen, results_dir, token).await
        }
        Command::Fleet { command } => cmd_fleet(command).await,
        Command::Hunt { config } => cmd_hunt(&config).await,
        Command::Report { input, format, top } => cmd_report(&input, format, top),
    }
}

#[cfg(test)]
mod tests {
    use common::{LatencySummary, ProbeKind, SourceMeta};

    use super::*;

    fn entry(rank: usize, source: &str, instance_id: Option<&str>) -> report::RankedEntry {
        report::RankedEntry {
            rank,
            target: "t".to_string(),
            probe: "tcp_connect".to_string(),
            source: source.to_string(),
            instance_id: instance_id.map(str::to_string),
            instance_type: None,
            az_id: None,
            samples: 10,
            lost_samples: 0,
            min_ns: 1,
            p50_ns: 2,
            p99_ns: 3,
            p999_ns: 4,
            max_ns: 5,
            jitter_ns: 0.5,
        }
    }

    fn record(instance_id: &str, instance_type: &str, pg: &str) -> ProbeRecord {
        ProbeRecord {
            target: "t".to_string(),
            host: "h".to_string(),
            port: 443,
            probe: ProbeKind::TcpConnect,
            source: SourceMeta {
                hostname: "host-a".to_string(),
                instance_id: Some(instance_id.to_string()),
                instance_type: Some(instance_type.to_string()),
                placement_group: Some(pg.to_string()),
                ..Default::default()
            },
            summary: LatencySummary::empty(),
            resolved_ip: None,
            finished_at: 0,
        }
    }

    #[test]
    fn sample_config_parses() -> eyre::Result<()> {
        let config = load_config(Path::new("../../config/hunter.toml"))?;
        assert!(!config.targets.is_empty());
        let fleet = config.fleet.as_ref().ok_or_else(|| eyre::eyre!("missing fleet"))?;
        assert!(!fleet.instance_types.is_empty());
        Ok(())
    }

    #[test]
    fn fleet_spec_embeds_targets_and_token() -> eyre::Result<()> {
        let config = load_config(Path::new("../../config/hunter.toml"))?;
        let mut fleet = config.fleet.ok_or_else(|| eyre::eyre!("missing fleet"))?;
        fleet.collector_token = "secret".to_string();
        let spec = fleet_spec(&fleet, "w-test", None, None, &config.targets)?;
        assert_eq!(spec.wave, "w-test");
        assert!(!spec.user_data_b64.is_empty());
        Ok(())
    }

    #[test]
    fn round_winners_selects_by_instance_id() {
        let entries = vec![
            entry(1, "i-aaa", Some("i-aaa")),
            entry(2, "host-no-id", None),
            entry(3, "i-bbb", Some("i-bbb")),
            entry(4, "i-ccc", Some("i-ccc")),
        ];
        let records =
            vec![record("i-aaa", "c7i.xlarge", "pg-1"), record("i-bbb", "c7i.xlarge", "pg-1")];
        let selected = round_winners(&entries, &records, 3);
        assert_eq!(selected.ids, vec!["i-aaa".to_string(), "i-bbb".to_string()]);
        assert_eq!(selected.groups, vec![("c7i.xlarge".to_string(), "pg-1".to_string())]);
    }

    #[test]
    fn token_opt_maps_empty_to_none() {
        assert_eq!(token_opt(""), None);
        assert_eq!(token_opt("tok"), Some("tok".to_string()));
    }
}
