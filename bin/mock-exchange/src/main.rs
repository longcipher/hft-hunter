//! Mock exchange server binary for latency probing and BDD testing.

use clap::Parser;
use eyre::WrapErr as _;
use tracing::info;

/// Rust mock exchange: WebSocket ACK server plus UDP echo endpoint.
#[derive(Debug, Parser)]
#[command(name = "mock-exchange", version, about)]
struct Args {
    /// TCP listen address for HTTP/WebSocket (`/health`, `/ws`).
    #[arg(long, default_value = "127.0.0.1:9001")]
    listen: String,

    /// Optional UDP echo listen address (disabled when omitted).
    #[arg(long)]
    udp_listen: Option<String>,
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    if let Some(udp_addr) = args.udp_listen {
        let socket = tokio::net::UdpSocket::bind(&udp_addr)
            .await
            .wrap_err_with(|| format!("failed to bind UDP {udp_addr}"))?;
        info!(%udp_addr, "udp echo listening");
        tokio::spawn(async move {
            if let Err(e) = mockex::serve_udp_echo(socket).await {
                tracing::error!(error = %e, "udp echo terminated");
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .wrap_err_with(|| format!("failed to bind {}", args.listen))?;
    info!(listen = %args.listen, "mock exchange listening");
    mockex::serve(listener).await.wrap_err("server error")?;
    Ok(())
}
