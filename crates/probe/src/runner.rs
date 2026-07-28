//! Probe run loop: measurement discipline and per-kind dispatch.

use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use common::{LatencySummary, ProbeKind, ProbeRecord, SourceMeta, Target, unix_now};
use stats::LatencyRecorder;
use tokio::net::UdpSocket;
use tracing::{debug, warn};

use crate::{MAX_LOSS_DIVISOR, ProbeError, icmp, net, ws};

/// Resolves the target authority to a socket address, preferring IPv4.
pub(crate) async fn resolve(target: &Target) -> Result<SocketAddr, ProbeError> {
    let authority = target.authority();
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(&authority).await?.collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or(ProbeError::Resolve(authority))
}

/// Nanoseconds since the Unix epoch (wall clock, used for UDP payloads).
fn unix_time_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Uses the pre-resolved address when given, otherwise resolves fresh.
async fn addr_or_resolve(
    target: &Target,
    resolved: Option<SocketAddr>,
) -> Result<SocketAddr, ProbeError> {
    match resolved {
        Some(addr) => Ok(addr),
        None => resolve(target).await,
    }
}

/// Runs a per-connection sampling loop for probers that create a new
/// connection (or datagram exchange) for every sample.
///
/// Individual iteration failures are counted as lost samples instead of
/// aborting the run; the run only fails once more than
/// `total / MAX_LOSS_DIVISOR` iterations have failed. Returns the recorder
/// together with the number of lost iterations.
async fn sample_loop<F, Fut>(
    target: &Target,
    mut probe_once: F,
) -> Result<(LatencyRecorder, u64), ProbeError>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<u64, ProbeError>>,
{
    let mut recorder = LatencyRecorder::new()?;
    let total = u64::from(target.warmup) + u64::from(target.samples);
    let max_failures = total / MAX_LOSS_DIVISOR;
    let mut failures = 0_u64;
    for i in 0..total {
        match probe_once(i).await {
            Ok(sample_ns) => {
                if i >= u64::from(target.warmup) {
                    recorder.record_ns(sample_ns);
                }
            }
            Err(e) => {
                failures += 1;
                if failures > max_failures {
                    return Err(e);
                }
                debug!(target = %target.name, iteration = i, error = %e, "probe iteration lost");
            }
        }
        if target.interval_ms > 0 {
            tokio::time::sleep(Duration::from_millis(target.interval_ms)).await;
        }
    }
    Ok((recorder, failures))
}

/// Result of one probe run: the latency summary plus the address probed.
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    /// Latency percentile summary, including the lost sample count.
    pub summary: LatencySummary,
    /// IP address the probe measured, when address resolution applies.
    pub resolved_ip: Option<IpAddr>,
}

/// Runs one probe kind against a target with the target's measurement
/// discipline (warmup discard, fixed sample count, fixed interval) and
/// returns the latency percentile summary.
pub async fn run_probe(target: &Target, kind: ProbeKind) -> Result<LatencySummary, ProbeError> {
    run_probe_resolved(target, kind, None).await.map(|outcome| outcome.summary)
}

/// Like [`run_probe`], but reuses a pre-resolved socket address when given
/// so every probe kind of a round measures the same endpoint, and reports
/// which IP was actually probed.
pub async fn run_probe_resolved(
    target: &Target,
    kind: ProbeKind,
    resolved: Option<SocketAddr>,
) -> Result<ProbeOutcome, ProbeError> {
    debug!(target = %target.name, probe = %kind, "starting probe run");
    let mut resolved_ip = None;
    let (recorder, lost) = match kind {
        ProbeKind::TcpConnect => {
            let addr = addr_or_resolve(target, resolved).await?;
            resolved_ip = Some(addr.ip());
            sample_loop(target, |_| net::tcp_connect_ns(addr)).await?
        }
        ProbeKind::TlsHandshake => {
            let addr = addr_or_resolve(target, resolved).await?;
            resolved_ip = Some(addr.ip());
            let config = net::tls_config();
            sample_loop(target, |_| {
                let config = config.clone();
                async move {
                    let (_tcp_ns, tls_ns) =
                        net::tls_handshake_ns(&target.host, addr, config).await?;
                    Ok(tls_ns)
                }
            })
            .await?
        }
        ProbeKind::Http => {
            let addr = addr_or_resolve(target, resolved).await?;
            resolved_ip = Some(addr.ip());
            let config = net::tls_config();
            sample_loop(target, |_| {
                net::http_ttfb_ns(&target.host, addr, &target.http_path, target.tls, config.clone())
            })
            .await?
        }
        ProbeKind::WsPing => {
            let mut recorder = LatencyRecorder::new()?;
            ws::ping_session(target, &mut recorder).await?;
            (recorder, 0)
        }
        ProbeKind::WsOrderCreate | ProbeKind::WsOrderCancel => {
            let mut create = LatencyRecorder::new()?;
            let mut cancel = LatencyRecorder::new()?;
            ws::order_session(target, &mut create, &mut cancel).await?;
            let recorder = if kind == ProbeKind::WsOrderCreate { create } else { cancel };
            (recorder, 0)
        }
        ProbeKind::Icmp => {
            let addr = addr_or_resolve(target, resolved).await?;
            resolved_ip = Some(addr.ip());
            let mut recorder = LatencyRecorder::new()?;
            let lost = icmp::icmp_session(target, addr.ip(), &mut recorder).await?;
            (recorder, lost)
        }
        ProbeKind::UdpRtt => {
            let addr = addr_or_resolve(target, resolved).await?;
            resolved_ip = Some(addr.ip());
            let bind_addr = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
            let socket = UdpSocket::bind(bind_addr).await?;
            socket.connect(addr).await?;
            sample_loop(target, |seq| net::udp_rtt_ns(&socket, seq, unix_time_ns())).await?
        }
    };
    let mut summary = recorder.summary();
    summary.lost_samples = lost;
    Ok(ProbeOutcome { summary, resolved_ip })
}

/// Runs every configured probe kind for every target and collects the
/// resulting [`ProbeRecord`]s.
///
/// Each target host is resolved once and the same address is reused across
/// all probe kinds so every measurement observes the same endpoint. Failed
/// probes are logged and skipped instead of aborting the round.
pub async fn probe_all(targets: &[Target], source: &SourceMeta) -> Vec<ProbeRecord> {
    let mut records = Vec::new();
    for target in targets {
        let resolved = match resolve(target).await {
            Ok(addr) => Some(addr),
            Err(e) => {
                warn!(
                    target = %target.name,
                    error = %e,
                    "resolution failed; each probe will resolve on its own"
                );
                None
            }
        };
        for kind in &target.protocols {
            match run_probe_resolved(target, *kind, resolved).await {
                Ok(outcome) => records.push(ProbeRecord {
                    target: target.name.clone(),
                    host: target.host.clone(),
                    port: target.port,
                    probe: *kind,
                    source: source.clone(),
                    summary: outcome.summary,
                    resolved_ip: outcome.resolved_ip,
                    finished_at: unix_now(),
                }),
                Err(e) => {
                    warn!(target = %target.name, probe = %kind, error = %e, "probe failed");
                }
            }
        }
    }
    records
}
