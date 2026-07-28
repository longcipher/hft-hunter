//! Multi-protocol latency probing engine.
//!
//! Each supported protocol measures one aspect of the network path to an
//! exchange endpoint using a monotonic clock ([`std::time::Instant`]) with
//! nanosecond resolution:
//!
//! * TCP connect, TLS handshake and HTTP time-to-first-byte (new connection per sample),
//! * WebSocket Ping/Pong and application-level order round-trips (single connection, repeated
//!   samples),
//! * ICMP echo and UDP echo round-trips.
//!
//! [`run_probe`] applies the measurement discipline configured on the
//! [`common::Target`]: warmup iterations are discarded, a fixed number of samples
//! is recorded, and iterations are spaced by a configurable interval.
//! [`probe_all`] runs every configured probe kind for a set of targets,
//! resolving each host once so all kinds measure the same endpoint.

pub mod discover;
mod icmp;
mod net;
mod runner;
mod ws;

use std::time::{Duration, Instant};

use common::ProbeKind;

pub use crate::runner::{ProbeOutcome, probe_all, run_probe, run_probe_resolved};

/// Default per-operation timeout applied to every probe iteration.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// A probe run tolerates up to `total / MAX_LOSS_DIVISOR` failed
/// iterations before the whole run is treated as failed.
pub(crate) const MAX_LOSS_DIVISOR: u64 = 5;

/// Converts an elapsed [`Instant`] duration to saturating nanoseconds.
pub(crate) fn elapsed_ns(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Errors produced by the probe engine.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// Underlying socket I/O failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// TLS setup or handshake failed.
    #[error("tls error: {0}")]
    Tls(String),
    /// WebSocket transport failed.
    #[error("websocket error: {0}")]
    Ws(String),
    /// The peer violated the expected application protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The operation did not complete within the timeout.
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    /// The probe kind is not usable against this target.
    #[error("unsupported probe kind: {0}")]
    Unsupported(ProbeKind),
    /// Hostname resolution produced no usable address.
    #[error("failed to resolve {0}")]
    Resolve(String),
    /// The statistics layer failed.
    #[error(transparent)]
    Stats(#[from] stats::StatsError),
    /// ICMP probing failed.
    #[error("icmp error: {0}")]
    Icmp(String),
}
