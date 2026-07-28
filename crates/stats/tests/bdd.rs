//! Cucumber BDD runner for the stats crate.

use std::time::Duration;

use cucumber::{World as _, given, then, when};
use stats::LatencyRecorder;

/// Shared state for the stats BDD scenarios.
#[derive(Debug, Default, cucumber::World)]
struct StatsWorld {
    recorder: Option<LatencyRecorder>,
    interval_log: Vec<u8>,
}

impl StatsWorld {
    fn recorder_mut(&mut self) -> &mut LatencyRecorder {
        // The Given step always initializes the recorder first.
        self.recorder.get_or_insert_with(|| {
            #[expect(clippy::unwrap_used, reason = "fixed bounds are always valid")]
            LatencyRecorder::new().unwrap()
        })
    }
}

fn parse_samples(list: &str) -> Vec<u64> {
    list.split(',').filter_map(|s| s.trim().parse::<u64>().ok()).collect()
}

#[given("an empty latency recorder")]
fn empty_recorder(world: &mut StatsWorld) {
    #[expect(clippy::unwrap_used, reason = "fixed bounds are always valid")]
    let rec = LatencyRecorder::new().unwrap();
    world.recorder = Some(rec);
}

#[when(expr = "I record the samples {}")]
fn record_samples(world: &mut StatsWorld, list: String) {
    for v in parse_samples(&list) {
        world.recorder_mut().record_ns(v);
    }
}

#[when(expr = "I merge a recorder containing the samples {}")]
fn merge_recorder(world: &mut StatsWorld, list: String) {
    #[expect(clippy::unwrap_used, reason = "fixed bounds are always valid")]
    let mut other = LatencyRecorder::new().unwrap();
    for v in parse_samples(&list) {
        other.record_ns(v);
    }
    #[expect(clippy::unwrap_used, reason = "identical bounds always merge")]
    world.recorder_mut().merge(&other).unwrap();
}

#[when("I export the histogram as an interval log")]
fn export_interval_log(world: &mut StatsWorld) {
    #[expect(clippy::unwrap_used, reason = "in-memory serialization cannot fail")]
    let log = world.recorder_mut().to_interval_log("bdd", Duration::from_secs(1)).unwrap();
    world.interval_log = log;
}

#[then(expr = "the summary has {int} samples")]
fn summary_sample_count(world: &mut StatsWorld, expected: u64) {
    assert_eq!(world.recorder_mut().summary().samples, expected);
}

#[then(expr = "the minimum is at most {int} nanoseconds")]
fn minimum_at_most(world: &mut StatsWorld, max_expected: u64) {
    assert!(world.recorder_mut().summary().min_ns <= max_expected);
}

#[then(expr = "the p50 is between {int} and {int} nanoseconds")]
fn p50_in_range(world: &mut StatsWorld, lo: u64, hi: u64) {
    let p50 = world.recorder_mut().summary().p50_ns;
    assert!(p50 >= lo && p50 <= hi, "p50 {p50} not in [{lo}, {hi}]");
}

#[then("the percentiles are monotonically non-decreasing")]
fn percentiles_monotonic(world: &mut StatsWorld) {
    let s = world.recorder_mut().summary();
    assert!(s.min_ns <= s.p50_ns);
    assert!(s.p50_ns <= s.p90_ns);
    assert!(s.p90_ns <= s.p99_ns);
    assert!(s.p99_ns <= s.p999_ns);
    assert!(s.p999_ns <= s.p9999_ns);
    assert!(s.p9999_ns <= s.max_ns);
}

#[then("the interval log starts with a comment header")]
fn interval_log_header(world: &mut StatsWorld) {
    let text = String::from_utf8_lossy(&world.interval_log);
    assert!(text.starts_with('#'), "interval log missing comment header");
}

#[tokio::main]
async fn main() {
    StatsWorld::run("../../features/stats").await;
}
