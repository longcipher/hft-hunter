//! WebSocket probers: Ping/Pong RTT and application-level order RTT.
//!
//! Both probers hold a single connection open and take repeated samples,
//! mirroring how a trading system keeps a hot exchange connection. The
//! order prober drives the mock-exchange protocol state machine:
//! Connecting -> Authenticating -> Subscribing -> Testing, measuring
//! `CREATE_ORDER` -> `BOOKED` and `CANCEL_ORDER` -> `DONE` round-trips.

use std::time::{Duration, Instant};

use common::Target;
use futures_util::{SinkExt as _, StreamExt as _};
use serde::Deserialize;
use stats::LatencyRecorder;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Bytes, Message},
};

use crate::{DEFAULT_TIMEOUT, ProbeError, elapsed_ns};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn ws_url(target: &Target) -> String {
    let scheme = if target.tls { "wss" } else { "ws" };
    format!("{scheme}://{}:{}{}", target.host, target.port, target.ws_path)
}

async fn connect(target: &Target) -> Result<WsStream, ProbeError> {
    let url = ws_url(target);
    let (stream, _response) = timeout(DEFAULT_TIMEOUT, connect_async(&url))
        .await
        .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))?
        .map_err(|e| ProbeError::Ws(e.to_string()))?;
    Ok(stream)
}

/// Server event on the order channel; only the discriminator and the
/// echoed order id matter for round-trip measurement.
#[derive(Debug, Deserialize)]
struct ServerEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    client_order_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

async fn next_event(stream: &mut WsStream) -> Result<ServerEvent, ProbeError> {
    loop {
        let frame = timeout(DEFAULT_TIMEOUT, stream.next())
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))?
            .ok_or_else(|| ProbeError::Ws("connection closed".to_string()))?
            .map_err(|e| ProbeError::Ws(e.to_string()))?;
        match frame {
            Message::Text(text) => {
                return serde_json::from_str::<ServerEvent>(&text)
                    .map_err(|e| ProbeError::Protocol(e.to_string()));
            }
            Message::Close(_) => {
                return Err(ProbeError::Ws("connection closed".to_string()));
            }
            // Pong and control frames are handled by the callers that
            // care about them; skip everything else here.
            _ => {}
        }
    }
}

async fn expect_event(stream: &mut WsStream, kind: &str) -> Result<ServerEvent, ProbeError> {
    let event = next_event(stream).await?;
    if event.kind == kind {
        Ok(event)
    } else if event.kind == "ERROR" {
        Err(ProbeError::Protocol(event.reason.unwrap_or_else(|| "unknown error".to_string())))
    } else {
        Err(ProbeError::Protocol(format!("expected {kind}, got {}", event.kind)))
    }
}

async fn send_text(stream: &mut WsStream, text: String) -> Result<(), ProbeError> {
    stream.send(Message::Text(text.into())).await.map_err(|e| ProbeError::Ws(e.to_string()))
}

/// Measures one WebSocket Ping -> Pong round-trip.
async fn ping_once(stream: &mut WsStream, seq: u64) -> Result<u64, ProbeError> {
    let payload = Bytes::copy_from_slice(&seq.to_be_bytes());
    let start = Instant::now();
    stream.send(Message::Ping(payload.clone())).await.map_err(|e| ProbeError::Ws(e.to_string()))?;
    loop {
        let frame = timeout(DEFAULT_TIMEOUT, stream.next())
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))?
            .ok_or_else(|| ProbeError::Ws("connection closed".to_string()))?
            .map_err(|e| ProbeError::Ws(e.to_string()))?;
        match frame {
            Message::Pong(body) if body == payload => return Ok(elapsed_ns(start)),
            Message::Close(_) => return Err(ProbeError::Ws("connection closed".to_string())),
            _ => {}
        }
    }
}

/// Runs the WebSocket Ping/Pong sampling loop on one connection.
pub(crate) async fn ping_session(
    target: &Target,
    recorder: &mut LatencyRecorder,
) -> Result<(), ProbeError> {
    let mut stream = connect(target).await?;
    let total = u64::from(target.warmup) + u64::from(target.samples);
    for i in 0..total {
        let rtt = ping_once(&mut stream, i).await?;
        if i >= u64::from(target.warmup) {
            recorder.record_ns(rtt);
        }
        if target.interval_ms > 0 {
            tokio::time::sleep(Duration::from_millis(target.interval_ms)).await;
        }
    }
    let _ = stream.close(None).await;
    Ok(())
}

/// Runs the order round-trip sampling loop on one connection.
///
/// Each iteration measures a `CREATE_ORDER` -> `BOOKED` round-trip and a
/// `CANCEL_ORDER` -> `DONE` round-trip; the two distributions are recorded
/// into separate recorders so they can be reported independently.
pub(crate) async fn order_session(
    target: &Target,
    create_recorder: &mut LatencyRecorder,
    cancel_recorder: &mut LatencyRecorder,
) -> Result<(), ProbeError> {
    let mut stream = connect(target).await?;

    // Authenticate and subscribe before entering the testing state.
    send_text(&mut stream, r#"{"type":"AUTHENTICATE","key":"hft-hunter"}"#.to_string()).await?;
    expect_event(&mut stream, "AUTHENTICATED").await?;
    send_text(&mut stream, r#"{"type":"SUBSCRIBE","channels":["orders"]}"#.to_string()).await?;
    expect_event(&mut stream, "SUBSCRIPTIONS").await?;

    let run_id = uuid::Uuid::new_v4();
    let total = u64::from(target.warmup) + u64::from(target.samples);
    for i in 0..total {
        let order_id = format!("{run_id}-{i}");
        // Encode outside the timed section to keep the hot path lean.
        let create = format!(r#"{{"type":"CREATE_ORDER","client_order_id":"{order_id}"}}"#);
        let cancel = format!(r#"{{"type":"CANCEL_ORDER","client_order_id":"{order_id}"}}"#);

        let create_start = Instant::now();
        send_text(&mut stream, create).await?;
        let booked = expect_event(&mut stream, "BOOKED").await?;
        let create_ns = elapsed_ns(create_start);
        if booked.client_order_id.as_deref() != Some(order_id.as_str()) {
            return Err(ProbeError::Protocol("BOOKED id mismatch".to_string()));
        }

        let cancel_start = Instant::now();
        send_text(&mut stream, cancel).await?;
        let done = expect_event(&mut stream, "DONE").await?;
        let cancel_ns = elapsed_ns(cancel_start);
        if done.client_order_id.as_deref() != Some(order_id.as_str()) {
            return Err(ProbeError::Protocol("DONE id mismatch".to_string()));
        }

        if i >= u64::from(target.warmup) {
            create_recorder.record_ns(create_ns);
            cancel_recorder.record_ns(cancel_ns);
        }
        if target.interval_ms > 0 {
            tokio::time::sleep(Duration::from_millis(target.interval_ms)).await;
        }
    }
    let _ = stream.close(None).await;
    Ok(())
}
