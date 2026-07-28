//! Mock exchange WebSocket server used as a latency probing target.
//!
//! Implements an echo-style order protocol compatible with the probe
//! engine's order round-trip state machine:
//!
//! * `AUTHENTICATE` -> `AUTHENTICATED`
//! * `SUBSCRIBE` -> `SUBSCRIPTIONS`
//! * `CREATE_ORDER` -> `BOOKED`
//! * `CANCEL_ORDER` -> `DONE`
//!
//! Messages are JSON objects with a `type` discriminator. The server never
//! matches orders; it acknowledges immediately so the measured round-trip
//! is pure network plus serialization latency. WebSocket Ping frames are
//! answered with Pong frames automatically by the transport.

use axum::{
    Router,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, UdpSocket};
use tracing::{debug, warn};

/// Inbound client message understood by the mock exchange.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClientMessage {
    /// Authentication request; always accepted.
    Authenticate {
        /// API key echoed back in logs only.
        #[serde(default)]
        key: String,
    },
    /// Channel subscription request; always accepted.
    Subscribe {
        /// Channels to subscribe to.
        #[serde(default)]
        channels: Vec<String>,
    },
    /// Order creation request; immediately acknowledged as booked.
    CreateOrder {
        /// Client-assigned order id echoed back.
        client_order_id: String,
    },
    /// Order cancel request; immediately acknowledged as done.
    CancelOrder {
        /// Client-assigned order id echoed back.
        client_order_id: String,
    },
}

/// Outbound server message.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ServerMessage {
    /// Authentication acknowledged.
    Authenticated,
    /// Subscription acknowledged.
    Subscriptions {
        /// Channels now subscribed.
        channels: Vec<String>,
    },
    /// Order accepted into the (virtual) book.
    Booked {
        /// Echoed client order id.
        client_order_id: String,
    },
    /// Order cancel completed.
    Done {
        /// Echoed client order id.
        client_order_id: String,
    },
    /// The request could not be parsed.
    Error {
        /// Human readable reason.
        reason: String,
    },
}

/// Builds the mock exchange HTTP/WebSocket router (`/health`, `/ws`).
pub fn router() -> Router {
    Router::new().route("/health", get(|| async { "ok" })).route("/ws", get(ws_upgrade))
}

async fn ws_upgrade(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_socket)
}

fn response_for(msg: &ClientMessage) -> ServerMessage {
    match msg {
        ClientMessage::Authenticate { .. } => ServerMessage::Authenticated,
        ClientMessage::Subscribe { channels } => {
            ServerMessage::Subscriptions { channels: channels.clone() }
        }
        ClientMessage::CreateOrder { client_order_id } => {
            ServerMessage::Booked { client_order_id: client_order_id.clone() }
        }
        ClientMessage::CancelOrder { client_order_id } => {
            ServerMessage::Done { client_order_id: client_order_id.clone() }
        }
    }
}

async fn handle_socket(mut socket: WebSocket) {
    while let Some(Ok(frame)) = socket.recv().await {
        let reply = match frame {
            Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(msg) => response_for(&msg),
                Err(e) => ServerMessage::Error { reason: e.to_string() },
            },
            Message::Close(_) => break,
            // Ping/Pong are handled by the transport; ignore binary frames.
            _ => continue,
        };
        let Ok(json) = serde_json::to_string(&reply) else {
            warn!("failed to encode server message");
            continue;
        };
        if socket.send(Message::Text(json.into())).await.is_err() {
            debug!("client disconnected");
            break;
        }
    }
}

/// Serves the mock exchange on an already-bound TCP listener.
pub async fn serve(listener: TcpListener) -> std::io::Result<()> {
    axum::serve(listener, router()).await
}

/// Serves a UDP echo endpoint used by the UDP round-trip prober.
///
/// Every received datagram is sent back to its source unchanged.
pub async fn serve_udp_echo(socket: UdpSocket) -> std::io::Result<()> {
    let mut buf = [0_u8; 2048];
    loop {
        let (len, peer) = socket.recv_from(&mut buf).await?;
        if let Some(payload) = buf.get(..len) {
            socket.send_to(payload, peer).await?;
        }
    }
}
