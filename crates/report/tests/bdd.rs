//! Cucumber BDD runner for the report crate.

use std::time::Duration;

use common::{LatencySummary, ProbeKind, ProbeRecord, SourceMeta};
use cucumber::{World as _, given, then, when};
use report::RankedEntry;

/// Shared state for the report BDD scenarios.
#[derive(Debug, Default, cucumber::World)]
struct ReportWorld {
    records: Vec<ProbeRecord>,
    entries: Vec<RankedEntry>,
    output: String,
    interval_log: Vec<u8>,
    reanalyzed: Option<LatencySummary>,
}

#[given(expr = "a probe record from {string} with p99 {int} nanoseconds")]
fn add_record(world: &mut ReportWorld, source: String, p99: u64) {
    world.records.push(ProbeRecord {
        target: "mock".to_string(),
        host: "127.0.0.1".to_string(),
        port: 9001,
        probe: ProbeKind::TcpConnect,
        source: SourceMeta { hostname: source, ..Default::default() },
        resolved_ip: None,
        summary: LatencySummary {
            samples: 10,
            min_ns: p99 / 2,
            p50_ns: p99 / 2,
            p99_ns: p99,
            max_ns: p99,
            ..LatencySummary::empty()
        },
        finished_at: 0,
    });
}

#[given(expr = "an interval log with the samples {}")]
fn build_interval_log(world: &mut ReportWorld, list: String) {
    #[expect(clippy::unwrap_used, reason = "fixed bounds are always valid")]
    let mut rec = stats::LatencyRecorder::new().unwrap();
    for v in list.split(',').filter_map(|s| s.trim().parse::<u64>().ok()) {
        rec.record_ns(v);
    }
    #[expect(clippy::unwrap_used, reason = "in-memory serialization cannot fail")]
    let log = rec.to_interval_log("bdd", Duration::from_secs(1)).unwrap();
    world.interval_log = log;
}

#[when("I rank the records")]
fn rank_records(world: &mut ReportWorld) {
    world.entries = report::rank(&world.records);
}

#[when(expr = "I render the report as {word}")]
fn render_report(world: &mut ReportWorld, format: String) {
    world.output = match format.as_str() {
        "markdown" => report::render_markdown(&world.entries),
        "csv" => report::render_csv(&world.entries),
        _ => {
            #[expect(clippy::unwrap_used, reason = "ranked entries always serialize")]
            let json = report::render_json(&world.entries).unwrap();
            json
        }
    };
}

#[when("I re-analyze the interval log")]
fn reanalyze(world: &mut ReportWorld) {
    #[expect(clippy::unwrap_used, reason = "the log was produced by stats above")]
    let summary = report::analyze_interval_log(&world.interval_log).unwrap();
    world.reanalyzed = Some(summary);
}

#[then(expr = "rank {int} belongs to {string}")]
fn rank_belongs_to(world: &mut ReportWorld, rank: usize, source: String) {
    let found = world.entries.iter().find(|e| e.rank == rank).map(|e| e.source.clone());
    assert_eq!(found.as_deref(), Some(source.as_str()));
}

#[then(expr = "there is exactly {int} winner")]
fn winner_count(world: &mut ReportWorld, expected: usize) {
    assert_eq!(report::winners(&world.entries).len(), expected);
}

#[then(expr = "the output contains {string}")]
fn output_contains(world: &mut ReportWorld, needle: String) {
    assert!(world.output.contains(&needle), "output does not contain {needle}: {}", world.output);
}

#[then("the output contains a winner marker")]
fn output_has_marker(world: &mut ReportWorld) {
    assert!(world.output.contains("\u{1f3c6}"), "missing winner marker");
}

#[then(expr = "the re-analyzed summary has {int} samples")]
fn reanalyzed_samples(world: &mut ReportWorld, expected: u64) {
    assert_eq!(world.reanalyzed.map(|s| s.samples), Some(expected));
}

#[tokio::main]
async fn main() {
    ReportWorld::run("../../features/report").await;
}
