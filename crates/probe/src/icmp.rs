//! ICMP echo prober built on surge-ping.

use std::net::IpAddr;

use common::Target;
use stats::LatencyRecorder;
use surge_ping::{Client, Config, ICMP, PingIdentifier, PingSequence};
use tracing::debug;

use crate::{MAX_LOSS_DIVISOR, ProbeError};

/// Runs the ICMP echo sampling loop against the resolved target address.
///
/// Individual echo failures are tolerated up to `total / MAX_LOSS_DIVISOR`
/// and returned as the lost sample count.
///
/// Requires permission to open ICMP sockets (root or `CAP_NET_RAW`,
/// depending on the platform).
pub(crate) async fn icmp_session(
    target: &Target,
    ip: IpAddr,
    recorder: &mut LatencyRecorder,
) -> Result<u64, ProbeError> {
    let config = match ip {
        IpAddr::V4(_) => Config::default(),
        IpAddr::V6(_) => Config::builder().kind(ICMP::V6).build(),
    };
    let client = Client::new(&config).map_err(|e| ProbeError::Icmp(e.to_string()))?;
    let ident = PingIdentifier((std::process::id() & 0xffff) as u16);
    let mut pinger = client.pinger(ip, ident).await;
    pinger.timeout(crate::DEFAULT_TIMEOUT);

    let payload = [0_u8; 32];
    let total = u64::from(target.warmup) + u64::from(target.samples);
    let max_failures = total / MAX_LOSS_DIVISOR;
    let mut failures = 0_u64;
    for i in 0..total {
        let seq = PingSequence((i & 0xffff) as u16);
        match pinger.ping(seq, &payload).await {
            Ok((_packet, rtt)) => {
                if i >= u64::from(target.warmup) {
                    recorder.record_ns(u64::try_from(rtt.as_nanos()).unwrap_or(u64::MAX));
                }
            }
            Err(e) => {
                failures += 1;
                if failures > max_failures {
                    return Err(ProbeError::Icmp(e.to_string()));
                }
                debug!(target = %target.name, iteration = i, error = %e, "icmp echo lost");
            }
        }
        if target.interval_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(target.interval_ms)).await;
        }
    }
    Ok(failures)
}
