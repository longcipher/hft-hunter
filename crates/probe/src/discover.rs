//! Endpoint discovery: DNS resolution, reverse lookup and TCP probing.
//!
//! Used by `hunter discover` to enumerate the IPs behind an exchange
//! hostname, reverse-resolve them (which often reveals the hosting AZ or
//! provider) and take a quick TCP connect latency reading per IP.

use std::net::{IpAddr, SocketAddr};

use serde::Serialize;

use crate::{ProbeError, net};

/// One discovered endpoint IP with its reverse name and quick latency.
#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredIp {
    /// Resolved IP address.
    pub ip: IpAddr,
    /// Reverse DNS name, when the PTR record exists.
    pub reverse: Option<String>,
    /// Median TCP connect latency in nanoseconds, when reachable.
    pub tcp_connect_ns: Option<u64>,
}

/// Resolves `host` and probes each IP on `port` with `samples` TCP
/// connects, returning the per-IP median connect latency.
pub async fn discover(
    host: &str,
    port: u16,
    samples: u32,
) -> Result<Vec<DiscoveredIp>, ProbeError> {
    let host_owned = host.to_string();
    let ips: Vec<IpAddr> = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<IpAddr>> {
        Ok(dns_lookup::lookup_host(&host_owned)?.collect())
    })
    .await
    .map_err(|e| ProbeError::Resolve(e.to_string()))??;
    if ips.is_empty() {
        return Err(ProbeError::Resolve(host.to_string()));
    }

    let mut results = Vec::with_capacity(ips.len());
    for ip in ips {
        let reverse = tokio::task::spawn_blocking(move || dns_lookup::lookup_addr(&ip).ok())
            .await
            .unwrap_or(None);
        let addr = SocketAddr::new(ip, port);
        let mut readings = Vec::with_capacity(samples as usize);
        for _ in 0..samples {
            match net::tcp_connect_ns(addr).await {
                Ok(ns) => readings.push(ns),
                Err(_) => break,
            }
        }
        readings.sort_unstable();
        let tcp_connect_ns = readings.get(readings.len() / 2).copied();
        results.push(DiscoveredIp { ip, reverse, tcp_connect_ns });
    }
    results.sort_by_key(|r| r.tcp_connect_ns.unwrap_or(u64::MAX));
    Ok(results)
}
