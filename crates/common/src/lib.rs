//! Shared domain types for the hft-hunter latency hunting suite.
//!
//! This crate defines the vocabulary shared by the probe engine, the
//! statistics layer, the collector and the reporting tools: probe targets,
//! probe kinds, latency summaries and probe result records.

use serde::{Deserialize, Serialize};

/// The protocol-level probe used to measure latency against a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// Time to complete a TCP three-way handshake (`connect()` latency).
    TcpConnect,
    /// Time to complete a TLS handshake on top of an established TCP stream.
    TlsHandshake,
    /// WebSocket Ping frame to Pong frame round-trip time.
    WsPing,
    /// Application-level order creation round-trip time over WebSocket
    /// (`CREATE_ORDER` to `BOOKED`).
    WsOrderCreate,
    /// Application-level order cancellation round-trip time over WebSocket
    /// (`CANCEL_ORDER` to `DONE`).
    WsOrderCancel,
    /// HTTP GET time-to-first-byte over a raw TCP (or TLS) stream.
    Http,
    /// ICMP echo request/reply round-trip time.
    Icmp,
    /// UDP echo round-trip time with a nanosecond timestamp payload.
    UdpRtt,
}

impl ProbeKind {
    /// Stable lowercase identifier used in file paths and reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TcpConnect => "tcp_connect",
            Self::TlsHandshake => "tls_handshake",
            Self::WsPing => "ws_ping",
            Self::WsOrderCreate => "ws_order_create",
            Self::WsOrderCancel => "ws_order_cancel",
            Self::Http => "http",
            Self::Icmp => "icmp",
            Self::UdpRtt => "udp_rtt",
        }
    }
}

impl core::fmt::Display for ProbeKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single endpoint to probe, together with its measurement discipline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// Human readable target name (for example `binance-ws`).
    pub name: String,
    /// Hostname or IP address of the endpoint.
    pub host: String,
    /// TCP or UDP port of the endpoint.
    pub port: u16,
    /// Whether TLS should be used for TLS/WS/HTTP probes.
    #[serde(default)]
    pub tls: bool,
    /// Request path for HTTP probes (for example `/api/v3/time`).
    #[serde(default = "default_http_path")]
    pub http_path: String,
    /// Request path for WebSocket probes (for example `/ws`).
    #[serde(default = "default_ws_path")]
    pub ws_path: String,
    /// Probe kinds to run against this target.
    pub protocols: Vec<ProbeKind>,
    /// Number of recorded samples per probe kind.
    #[serde(default = "default_samples")]
    pub samples: u32,
    /// Number of warmup iterations discarded before recording.
    #[serde(default = "default_warmup")]
    pub warmup: u32,
    /// Delay between consecutive probe iterations, in milliseconds.
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
}

fn default_http_path() -> String {
    "/".to_string()
}

fn default_ws_path() -> String {
    "/ws".to_string()
}

const fn default_samples() -> u32 {
    100
}

const fn default_warmup() -> u32 {
    5
}

const fn default_interval_ms() -> u64 {
    50
}

impl Target {
    /// `host:port` authority string for socket addresses and URLs.
    #[must_use]
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Percentile summary of a latency distribution, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LatencySummary {
    /// Number of recorded samples.
    pub samples: u64,
    /// Minimum observed latency in nanoseconds.
    pub min_ns: u64,
    /// 50th percentile (median) latency in nanoseconds.
    pub p50_ns: u64,
    /// 90th percentile latency in nanoseconds.
    pub p90_ns: u64,
    /// 99th percentile latency in nanoseconds.
    pub p99_ns: u64,
    /// 99.9th percentile latency in nanoseconds.
    pub p999_ns: u64,
    /// 99.99th percentile latency in nanoseconds.
    pub p9999_ns: u64,
    /// Maximum observed latency in nanoseconds.
    pub max_ns: u64,
    /// Arithmetic mean latency in nanoseconds.
    pub mean_ns: f64,
    /// Standard deviation (jitter) in nanoseconds.
    pub stddev_ns: f64,
    /// Number of probe iterations that failed and were not recorded.
    #[serde(default)]
    pub lost_samples: u64,
}

impl LatencySummary {
    /// A summary with zero samples and all statistics set to zero.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            samples: 0,
            min_ns: 0,
            p50_ns: 0,
            p90_ns: 0,
            p99_ns: 0,
            p999_ns: 0,
            p9999_ns: 0,
            max_ns: 0,
            mean_ns: 0.0,
            stddev_ns: 0.0,
            lost_samples: 0,
        }
    }
}

/// Metadata describing the machine that produced a measurement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMeta {
    /// Hostname of the probing machine.
    pub hostname: String,
    /// EC2 instance id, if running on AWS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// EC2 instance type, if running on AWS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_type: Option<String>,
    /// Availability zone name (for example `ap-northeast-1a`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub az: Option<String>,
    /// Account-independent availability zone id (for example `apne1-az4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub az_id: Option<String>,
    /// Cluster placement group name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_group: Option<String>,
    /// Hunting wave label this source belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave: Option<String>,
}

/// One completed probe run: who measured what, and the resulting summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeRecord {
    /// Name of the probed target.
    pub target: String,
    /// Endpoint host that was probed.
    pub host: String,
    /// Endpoint port that was probed.
    pub port: u16,
    /// Probe kind that produced this record.
    pub probe: ProbeKind,
    /// Metadata of the probing machine.
    pub source: SourceMeta,
    /// Latency percentile summary in nanoseconds.
    pub summary: LatencySummary,
    /// IP address the hostname resolved to for this run, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_ip: Option<std::net::IpAddr>,
    /// Unix timestamp (seconds) when the run finished.
    pub finished_at: u64,
}

/// Current Unix time in whole seconds, saturating to zero on clock skew.
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Errors shared across hft-hunter crates.
#[derive(Debug, thiserror::Error)]
pub enum CommonError {
    /// A configuration value was invalid.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn probe_kind_display_roundtrip() {
        let kinds = [
            ProbeKind::TcpConnect,
            ProbeKind::TlsHandshake,
            ProbeKind::WsPing,
            ProbeKind::WsOrderCreate,
            ProbeKind::WsOrderCancel,
            ProbeKind::Http,
            ProbeKind::Icmp,
            ProbeKind::UdpRtt,
        ];
        for kind in kinds {
            assert_eq!(kind.to_string(), kind.as_str());
        }
    }

    #[test]
    fn target_defaults_apply() -> Result<(), serde_json::Error> {
        let target: Target = serde_json::from_str(
            r#"{"name":"t","host":"127.0.0.1","port":9000,"protocols":["tcp_connect"]}"#,
        )?;
        assert_eq!(target.samples, 100);
        assert_eq!(target.warmup, 5);
        assert_eq!(target.interval_ms, 50);
        assert!(!target.tls);
        assert_eq!(target.authority(), "127.0.0.1:9000");
        Ok(())
    }

    proptest! {
        #[test]
        fn probe_record_serde_roundtrip(
            samples in 0_u64..1_000_000,
            min in 0_u64..1_000_000,
            port in 1_u16..u16::MAX,
        ) {
            let record = ProbeRecord {
                target: "t".to_string(),
                host: "h".to_string(),
                port,
                probe: ProbeKind::TcpConnect,
                source: SourceMeta { hostname: "hn".to_string(), ..Default::default() },
                summary: LatencySummary { samples, min_ns: min, ..LatencySummary::empty() },
                resolved_ip: None,
                finished_at: 0,
            };
            let json = serde_json::to_string(&record).map_err(|e| {
                TestCaseError::fail(e.to_string())
            })?;
            let back: ProbeRecord = serde_json::from_str(&json).map_err(|e| {
                TestCaseError::fail(e.to_string())
            })?;
            prop_assert_eq!(record, back);
        }
    }
}
