//! Cucumber BDD runner for the probe crate.
//!
//! Spawns an in-process mock exchange (and an optional UDP echo server)
//! and drives the probe engine end to end over localhost.

use common::{LatencySummary, ProbeKind, Target};
use cucumber::{World as _, given, then, when};

/// Shared state for the probe BDD scenarios.
#[derive(Debug, Default, cucumber::World)]
struct ProbeWorld {
    /// TCP port of the in-process mock exchange.
    ws_port: u16,
    /// UDP port of the in-process echo server, when started.
    udp_port: u16,
    /// Summary produced by the last probe run.
    summary: Option<LatencySummary>,
}

fn parse_kind(name: &str) -> ProbeKind {
    match name {
        "tcp_connect" => ProbeKind::TcpConnect,
        "tls_handshake" => ProbeKind::TlsHandshake,
        "ws_ping" => ProbeKind::WsPing,
        "ws_order_create" => ProbeKind::WsOrderCreate,
        "ws_order_cancel" => ProbeKind::WsOrderCancel,
        "http" => ProbeKind::Http,
        "icmp" => ProbeKind::Icmp,
        "udp_rtt" => ProbeKind::UdpRtt,
        other => panic_kind(other),
    }
}

#[expect(clippy::panic, reason = "invalid feature files must fail loudly")]
fn panic_kind(name: &str) -> ProbeKind {
    panic!("unknown probe kind in feature file: {name}");
}

#[given("a running mock exchange")]
async fn start_mock_exchange(world: &mut ProbeWorld) {
    #[expect(clippy::unwrap_used, reason = "binding an ephemeral port cannot fail")]
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    #[expect(clippy::unwrap_used, reason = "freshly bound listener has an address")]
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = mockex::serve(listener).await;
    });
    world.ws_port = port;
}

#[given("a running udp echo server")]
async fn start_udp_echo(world: &mut ProbeWorld) {
    #[expect(clippy::unwrap_used, reason = "binding an ephemeral port cannot fail")]
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    #[expect(clippy::unwrap_used, reason = "freshly bound socket has an address")]
    let port = socket.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = mockex::serve_udp_echo(socket).await;
    });
    world.udp_port = port;
}

#[when(expr = "I run a {word} probe with {int} samples and {int} warmup rounds")]
async fn run_probe(world: &mut ProbeWorld, kind: String, samples: u32, warmup: u32) {
    let kind = parse_kind(&kind);
    let port = if kind == ProbeKind::UdpRtt { world.udp_port } else { world.ws_port };
    let target = Target {
        name: "mockex".to_string(),
        host: "127.0.0.1".to_string(),
        port,
        tls: false,
        http_path: "/health".to_string(),
        ws_path: "/ws".to_string(),
        protocols: vec![kind],
        samples,
        warmup,
        interval_ms: 0,
    };
    #[expect(clippy::unwrap_used, reason = "probing the local mock must succeed")]
    let summary = probe::run_probe(&target, kind).await.unwrap();
    world.summary = Some(summary);
}

fn summary(world: &ProbeWorld) -> &LatencySummary {
    #[expect(clippy::expect_used, reason = "Then steps always follow a When step")]
    world.summary.as_ref().expect("no probe summary recorded")
}

#[then(expr = "the summary has {int} samples")]
fn summary_samples(world: &mut ProbeWorld, expected: u64) {
    assert_eq!(summary(world).samples, expected);
}

#[then("every percentile is greater than zero")]
fn percentiles_positive(world: &mut ProbeWorld) {
    let s = summary(world);
    assert!(s.min_ns > 0, "min must be positive");
    assert!(s.p50_ns > 0, "p50 must be positive");
    assert!(s.p99_ns > 0, "p99 must be positive");
    assert!(s.max_ns > 0, "max must be positive");
}

#[then("the percentiles are monotonically non-decreasing")]
fn percentiles_monotonic(world: &mut ProbeWorld) {
    let s = summary(world);
    assert!(s.min_ns <= s.p50_ns);
    assert!(s.p50_ns <= s.p90_ns);
    assert!(s.p90_ns <= s.p99_ns);
    assert!(s.p99_ns <= s.p999_ns);
    assert!(s.p999_ns <= s.p9999_ns);
    assert!(s.p9999_ns <= s.max_ns);
}

#[tokio::main]
async fn main() {
    ProbeWorld::run("../../features/probe").await;
}
