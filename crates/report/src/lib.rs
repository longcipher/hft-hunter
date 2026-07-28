//! Report generation: latency ranking tables in Markdown, CSV and JSON,
//! plus offline re-analysis of HdrHistogram interval logs (`.hlog`).
//!
//! Groups probe records by `(target, probe)` and ranks the measurement
//! sources by p99 latency so the lowest-latency instance (the hunting
//! winner) is immediately visible.

use std::collections::HashMap;

use base64::Engine as _;
use common::{LatencySummary, ProbeKind, ProbeRecord};
use hdrhistogram::{
    Histogram,
    serialization::{
        Deserializer,
        interval_log::{IntervalLogIterator, LogEntry},
    },
};
use serde::Serialize;

/// Errors produced while rendering reports.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// JSON encoding failed.
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    /// An interval log could not be parsed or re-analyzed.
    #[error("interval log error: {0}")]
    Hlog(String),
}

/// One ranked row: a measurement source's summary for a target/probe pair.
#[derive(Debug, Clone, Serialize)]
pub struct RankedEntry {
    /// Rank within the target/probe group (1 = lowest p99).
    pub rank: usize,
    /// Target name.
    pub target: String,
    /// Probe kind identifier.
    pub probe: String,
    /// Source hostname (or instance id).
    pub source: String,
    /// EC2 instance id, when known; lets orchestration match winners
    /// without fragile hostname reverse lookups.
    pub instance_id: Option<String>,
    /// EC2 instance type, when known.
    pub instance_type: Option<String>,
    /// Availability zone id, when known.
    pub az_id: Option<String>,
    /// Sample count.
    pub samples: u64,
    /// Number of probe iterations that failed or timed out.
    pub lost_samples: u64,
    /// Minimum latency in nanoseconds.
    pub min_ns: u64,
    /// Median latency in nanoseconds.
    pub p50_ns: u64,
    /// 99th percentile latency in nanoseconds.
    pub p99_ns: u64,
    /// 99.9th percentile latency in nanoseconds.
    pub p999_ns: u64,
    /// Maximum latency in nanoseconds.
    pub max_ns: u64,
    /// Jitter (standard deviation) in nanoseconds.
    pub jitter_ns: f64,
}

/// Identity key of a record's measurement source: the EC2 instance id
/// when known, otherwise the hostname.
fn source_key(record: &ProbeRecord) -> &str {
    record.source.instance_id.as_deref().unwrap_or(&record.source.hostname)
}

/// Ranks records within each `(target, probe)` group by p99 latency.
///
/// Records are first deduplicated to the latest record (maximum
/// `finished_at`; ties keep either) per `(target, probe, source)` identity,
/// where the source identity is the instance id when present and the
/// hostname otherwise. This prevents a single source that uploaded several
/// runs from occupying multiple ranks within one group.
#[must_use]
pub fn rank(records: &[ProbeRecord]) -> Vec<RankedEntry> {
    let mut latest: HashMap<(&str, ProbeKind, &str), &ProbeRecord> = HashMap::new();
    for record in records {
        let key = (record.target.as_str(), record.probe, source_key(record));
        latest
            .entry(key)
            .and_modify(|existing| {
                if record.finished_at > existing.finished_at {
                    *existing = record;
                }
            })
            .or_insert(record);
    }

    let mut sorted: Vec<&ProbeRecord> = latest.into_values().collect();
    sorted.sort_by(|a, b| {
        (&a.target, a.probe.as_str(), a.summary.p99_ns).cmp(&(
            &b.target,
            b.probe.as_str(),
            b.summary.p99_ns,
        ))
    });

    let mut entries = Vec::with_capacity(sorted.len());
    let mut current_group: Option<(String, String)> = None;
    let mut rank_in_group = 0_usize;
    for record in sorted {
        let group = (record.target.clone(), record.probe.to_string());
        if current_group.as_ref() == Some(&group) {
            rank_in_group += 1;
        } else {
            current_group = Some(group);
            rank_in_group = 1;
        }
        entries.push(RankedEntry {
            rank: rank_in_group,
            target: record.target.clone(),
            probe: record.probe.to_string(),
            source: record.source.hostname.clone(),
            instance_id: record.source.instance_id.clone(),
            instance_type: record.source.instance_type.clone(),
            az_id: record.source.az_id.clone(),
            samples: record.summary.samples,
            lost_samples: record.summary.lost_samples,
            min_ns: record.summary.min_ns,
            p50_ns: record.summary.p50_ns,
            p99_ns: record.summary.p99_ns,
            p999_ns: record.summary.p999_ns,
            max_ns: record.summary.max_ns,
            jitter_ns: record.summary.stddev_ns,
        });
    }
    entries
}

/// Formats nanoseconds with an adaptive unit (`ns`, `us`, `ms`).
#[must_use]
pub fn format_ns(ns: u64) -> String {
    if ns >= 1_000_000 {
        format!("{:.3}ms", ns as f64 / 1_000_000.0)
    } else if ns >= 1_000 {
        format!("{:.2}us", ns as f64 / 1_000.0)
    } else {
        format!("{ns}ns")
    }
}

/// Renders ranked entries as a Markdown table; rank-1 rows are marked as
/// winners.
#[must_use]
pub fn render_markdown(entries: &[RankedEntry]) -> String {
    let mut out = String::new();
    out.push_str(
        "| # | target | probe | source | type | az-id | n | lost | min | p50 | p99 | p99.9 | max | jitter |\n",
    );
    out.push_str("|---|--------|-------|--------|------|-------|---|------|-----|-----|-----|-------|-----|--------|\n");
    for e in entries {
        let marker = if e.rank == 1 { " 🏆" } else { "" };
        out.push_str(&format!(
            "| {}{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            e.rank,
            marker,
            e.target,
            e.probe,
            e.source,
            e.instance_type.as_deref().unwrap_or("-"),
            e.az_id.as_deref().unwrap_or("-"),
            e.samples,
            e.lost_samples,
            format_ns(e.min_ns),
            format_ns(e.p50_ns),
            format_ns(e.p99_ns),
            format_ns(e.p999_ns),
            format_ns(e.max_ns),
            format_ns(e.jitter_ns as u64),
        ));
    }
    out
}

/// Renders ranked entries as CSV with a header row.
#[must_use]
pub fn render_csv(entries: &[RankedEntry]) -> String {
    let mut out = String::from(
        "rank,target,probe,source,instance_type,az_id,samples,lost_samples,min_ns,p50_ns,p99_ns,p999_ns,max_ns,jitter_ns\n",
    );
    for e in entries {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{:.0}\n",
            e.rank,
            e.target,
            e.probe,
            e.source,
            e.instance_type.as_deref().unwrap_or(""),
            e.az_id.as_deref().unwrap_or(""),
            e.samples,
            e.lost_samples,
            e.min_ns,
            e.p50_ns,
            e.p99_ns,
            e.p999_ns,
            e.max_ns,
            e.jitter_ns,
        ));
    }
    out
}

/// Renders ranked entries as pretty-printed JSON.
pub fn render_json(entries: &[RankedEntry]) -> Result<String, ReportError> {
    Ok(serde_json::to_string_pretty(entries)?)
}

/// Returns the winning sources (rank 1 rows), used for keep/kill
/// decisions during a hunt.
#[must_use]
pub fn winners(entries: &[RankedEntry]) -> Vec<&RankedEntry> {
    entries.iter().filter(|e| e.rank == 1).collect()
}

/// Re-analyzes an HdrHistogram interval log (`.hlog`): merges every
/// interval histogram in the log and returns the percentile summary.
pub fn analyze_interval_log(log: &[u8]) -> Result<LatencySummary, ReportError> {
    let mut deserializer = Deserializer::new();
    let mut merged: Option<Histogram<u64>> = None;
    for entry in IntervalLogIterator::new(log) {
        let entry = entry.map_err(|e| ReportError::Hlog(format!("{e:?}")))?;
        let LogEntry::Interval(interval) = entry else {
            continue;
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(interval.encoded_histogram())
            .map_err(|e| ReportError::Hlog(e.to_string()))?;
        let histogram: Histogram<u64> = deserializer
            .deserialize(&mut bytes.as_slice())
            .map_err(|e| ReportError::Hlog(e.to_string()))?;
        match merged.as_mut() {
            Some(m) => m.add(&histogram).map_err(|e| ReportError::Hlog(e.to_string()))?,
            None => merged = Some(histogram),
        }
    }
    let Some(h) = merged else {
        return Ok(LatencySummary::empty());
    };
    Ok(LatencySummary {
        samples: h.len(),
        min_ns: h.min(),
        p50_ns: h.value_at_percentile(50.0),
        p90_ns: h.value_at_percentile(90.0),
        p99_ns: h.value_at_percentile(99.0),
        p999_ns: h.value_at_percentile(99.9),
        p9999_ns: h.value_at_percentile(99.99),
        max_ns: h.max(),
        mean_ns: h.mean(),
        stddev_ns: h.stdev(),
        lost_samples: 0,
    })
}

#[cfg(test)]
mod tests {
    use common::{LatencySummary, ProbeKind, SourceMeta};

    use super::*;

    fn record(source: &str, p99: u64, finished_at: u64) -> ProbeRecord {
        ProbeRecord {
            target: "mock".to_string(),
            host: "127.0.0.1".to_string(),
            port: 1,
            probe: ProbeKind::TcpConnect,
            source: SourceMeta { hostname: source.to_string(), ..Default::default() },
            resolved_ip: None,
            summary: LatencySummary { samples: 10, p99_ns: p99, ..LatencySummary::empty() },
            finished_at,
        }
    }

    fn record_with_instance(source: &str, instance_id: &str, p99: u64) -> ProbeRecord {
        let mut rec = record(source, p99, 0);
        rec.source.instance_id = Some(instance_id.to_string());
        rec
    }

    #[test]
    fn ranks_by_p99_within_group() {
        let entries = rank(&[record("slow", 900, 0), record("fast", 100, 0)]);
        assert_eq!(entries.len(), 2);
        let first = entries.first();
        assert_eq!(first.map(|e| e.source.as_str()), Some("fast"));
        assert_eq!(first.map(|e| e.rank), Some(1));
        assert_eq!(winners(&entries).len(), 1);
    }

    #[test]
    fn markdown_contains_winner_marker() {
        let entries = rank(&[record("a", 100, 0)]);
        let md = render_markdown(&entries);
        assert!(md.contains("🏆"));
        assert!(md.contains("| target |"));
    }

    #[test]
    fn dedup_keeps_latest_record_per_source() {
        let entries = rank(&[record("host", 100, 10), record("host", 900, 20)]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.first().map(|e| e.p99_ns), Some(900));
    }

    #[test]
    fn instance_id_preferred_as_identity() {
        let entries = rank(&[
            record_with_instance("host", "i-aaa", 100),
            record_with_instance("host", "i-bbb", 900),
        ]);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn format_ns_units() {
        assert_eq!(format_ns(500), "500ns");
        assert_eq!(format_ns(1_500), "1.50us");
        assert_eq!(format_ns(2_500_000), "2.500ms");
    }

    #[test]
    fn interval_log_roundtrip() -> Result<(), ReportError> {
        let mut rec =
            stats::LatencyRecorder::new().map_err(|e| ReportError::Hlog(e.to_string()))?;
        for v in [1_000_u64, 2_000, 3_000] {
            rec.record_ns(v);
        }
        let log = rec
            .to_interval_log("bdd", core::time::Duration::from_secs(1))
            .map_err(|e| ReportError::Hlog(e.to_string()))?;
        let summary = analyze_interval_log(&log)?;
        assert_eq!(summary.samples, 3);
        assert_eq!(summary.min_ns, rec.summary().min_ns);
        assert_eq!(summary.p99_ns, rec.summary().p99_ns);
        Ok(())
    }
}
