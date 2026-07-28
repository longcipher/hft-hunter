//! Latency statistics built on HDR Histogram.
//!
//! Wraps [`hdrhistogram::Histogram`] with a recorder tuned for network
//! latency measurements: nanosecond values from 1ns to 1 hour with three
//! significant digits, percentile summaries, merging across probes, and
//! HdrHistogram interval-log (`.hlog`) export.

use std::time::Duration;

use common::LatencySummary;
use hdrhistogram::{
    Histogram,
    serialization::{
        Serializer as _, V2DeflateSerializer,
        interval_log::{IntervalLogWriterBuilder, Tag},
    },
};

/// Lowest trackable latency value: 1 nanosecond.
pub const MIN_LATENCY_NS: u64 = 1;
/// Highest trackable latency value: 1 hour in nanoseconds.
pub const MAX_LATENCY_NS: u64 = 3_600_000_000_000;
/// Number of significant value digits kept by the histogram.
pub const SIGFIGS: u8 = 3;

/// Errors produced by the statistics layer.
#[derive(Debug, thiserror::Error)]
pub enum StatsError {
    /// The underlying histogram could not be created.
    #[error("failed to create histogram: {0}")]
    Creation(String),
    /// A histogram merge failed (incompatible ranges).
    #[error("failed to merge histograms: {0}")]
    Merge(String),
    /// Interval log serialization failed.
    #[error("failed to write interval log: {0}")]
    IntervalLog(String),
}

/// Records nanosecond latency samples into an HDR histogram.
#[derive(Debug, Clone)]
pub struct LatencyRecorder {
    histogram: Histogram<u64>,
}

impl LatencyRecorder {
    /// Creates a recorder covering 1ns to 1h with 3 significant digits.
    pub fn new() -> Result<Self, StatsError> {
        let histogram = Histogram::new_with_bounds(MIN_LATENCY_NS, MAX_LATENCY_NS, SIGFIGS)
            .map_err(|e| StatsError::Creation(e.to_string()))?;
        Ok(Self { histogram })
    }

    /// Records one latency sample in nanoseconds.
    ///
    /// Values are saturated to the trackable range so recording never fails
    /// on outliers.
    pub fn record_ns(&mut self, value_ns: u64) {
        let clamped = value_ns.clamp(MIN_LATENCY_NS, MAX_LATENCY_NS);
        self.histogram.saturating_record(clamped);
    }

    /// Records a [`Duration`] as a nanosecond sample.
    pub fn record(&mut self, duration: Duration) {
        self.record_ns(u64::try_from(duration.as_nanos()).unwrap_or(MAX_LATENCY_NS));
    }

    /// Number of recorded samples.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.histogram.len()
    }

    /// Returns `true` when no samples have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.histogram.is_empty()
    }

    /// Merges another recorder's samples into this one.
    pub fn merge(&mut self, other: &Self) -> Result<(), StatsError> {
        self.histogram.add(&other.histogram).map_err(|e| StatsError::Merge(e.to_string()))
    }

    /// Latency at the given percentile (0.0 to 100.0), in nanoseconds.
    #[must_use]
    pub fn value_at_percentile(&self, percentile: f64) -> u64 {
        self.histogram.value_at_percentile(percentile)
    }

    /// Produces a percentile summary of everything recorded so far.
    #[must_use]
    pub fn summary(&self) -> LatencySummary {
        if self.histogram.is_empty() {
            return LatencySummary::empty();
        }
        LatencySummary {
            samples: self.histogram.len(),
            min_ns: self.histogram.min(),
            p50_ns: self.histogram.value_at_percentile(50.0),
            p90_ns: self.histogram.value_at_percentile(90.0),
            p99_ns: self.histogram.value_at_percentile(99.0),
            p999_ns: self.histogram.value_at_percentile(99.9),
            p9999_ns: self.histogram.value_at_percentile(99.99),
            max_ns: self.histogram.max(),
            mean_ns: self.histogram.mean(),
            stddev_ns: self.histogram.stdev(),
            lost_samples: 0,
        }
    }

    /// Serializes the histogram as a single-interval HdrHistogram
    /// interval log (`.hlog`), compatible with standard HDR tooling.
    pub fn to_interval_log(&self, tag: &str, interval: Duration) -> Result<Vec<u8>, StatsError> {
        let mut buf = Vec::new();
        let mut serializer = V2DeflateSerializer::new();
        {
            let mut writer = IntervalLogWriterBuilder::new()
                .add_comment("hft-hunter latency log")
                .with_max_value_divisor(1.0)
                .begin_log_with(&mut buf, &mut serializer)
                .map_err(|e| StatsError::IntervalLog(e.to_string()))?;
            writer
                .write_histogram(&self.histogram, Duration::ZERO, interval, Tag::new(tag))
                .map_err(|e| StatsError::IntervalLog(e.to_string()))?;
        }
        Ok(buf)
    }

    /// Serializes the raw histogram with the V2+Deflate wire format.
    pub fn to_v2_bytes(&self) -> Result<Vec<u8>, StatsError> {
        let mut buf = Vec::new();
        V2DeflateSerializer::new()
            .serialize(&self.histogram, &mut buf)
            .map_err(|e| StatsError::IntervalLog(e.to_string()))?;
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn recorder_with(values: &[u64]) -> Result<LatencyRecorder, StatsError> {
        let mut rec = LatencyRecorder::new()?;
        for v in values {
            rec.record_ns(*v);
        }
        Ok(rec)
    }

    #[test]
    fn empty_summary_is_zero() -> Result<(), StatsError> {
        let rec = LatencyRecorder::new()?;
        assert!(rec.is_empty());
        assert_eq!(rec.summary(), LatencySummary::empty());
        Ok(())
    }

    #[test]
    fn summary_of_known_values() -> Result<(), StatsError> {
        let rec = recorder_with(&[100, 200, 300, 400, 500])?;
        let s = rec.summary();
        assert_eq!(s.samples, 5);
        assert_eq!(s.min_ns, 100);
        assert!(s.max_ns >= 500);
        assert!(s.p50_ns >= 100 && s.p50_ns <= s.max_ns);
        Ok(())
    }

    #[test]
    fn interval_log_has_header() -> Result<(), StatsError> {
        let rec = recorder_with(&[1_000, 2_000])?;
        let log = rec.to_interval_log("probe", Duration::from_secs(1))?;
        let text = String::from_utf8_lossy(&log);
        assert!(text.contains("hft-hunter latency log"));
        Ok(())
    }

    proptest! {
        #[test]
        fn percentiles_are_monotonic(values in prop::collection::vec(1_u64..10_000_000, 1..200)) {
            let rec = recorder_with(&values).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let s = rec.summary();
            prop_assert!(s.min_ns <= s.p50_ns);
            prop_assert!(s.p50_ns <= s.p90_ns);
            prop_assert!(s.p90_ns <= s.p99_ns);
            prop_assert!(s.p99_ns <= s.p999_ns);
            prop_assert!(s.p999_ns <= s.p9999_ns);
            prop_assert!(s.p9999_ns <= s.max_ns);
        }

        #[test]
        fn merge_matches_combined_recording(
            a in prop::collection::vec(1_u64..1_000_000, 1..100),
            b in prop::collection::vec(1_u64..1_000_000, 1..100),
        ) {
            let mut merged = recorder_with(&a).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let other = recorder_with(&b).map_err(|e| TestCaseError::fail(e.to_string()))?;
            merged.merge(&other).map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mut combined_values = a.clone();
            combined_values.extend_from_slice(&b);
            let combined = recorder_with(&combined_values)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            prop_assert_eq!(merged.summary(), combined.summary());
        }
    }
}
