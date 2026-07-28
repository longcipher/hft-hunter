//! Result collection: collector HTTP service, partitioned JSONL storage,
//! agent-side reporting client and EC2 instance metadata (IMDSv2).

pub mod imds;
mod sink;

use std::{net::SocketAddr, path::PathBuf};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use common::ProbeRecord;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tracing::info;

pub use crate::sink::partition_path;

/// Errors produced by the collection layer.
#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    /// Socket or file I/O failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON encoding or decoding failed.
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    /// The collector rejected an upload.
    #[error("upload rejected: {0}")]
    Upload(String),
}

#[derive(Clone)]
struct CollectorState {
    tx: mpsc::Sender<ProbeRecord>,
    token: Option<String>,
}

impl std::fmt::Debug for CollectorState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollectorState").finish_non_exhaustive()
    }
}

async fn post_results(
    State(state): State<CollectorState>,
    headers: HeaderMap,
    Json(records): Json<Vec<ProbeRecord>>,
) -> StatusCode {
    if let Some(token) = &state.token {
        let expected = format!("Bearer {token}");
        let authorized = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == expected);
        if !authorized {
            return StatusCode::UNAUTHORIZED;
        }
    }
    for record in records {
        if state.tx.send(record).await.is_err() {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
    }
    StatusCode::ACCEPTED
}

/// Builds the collector router (`GET /health`, `POST /v1/results`).
///
/// When `token` is `Some`, uploads must carry a matching
/// `Authorization: Bearer <token>` header or they are rejected with 401.
pub fn router(tx: mpsc::Sender<ProbeRecord>, token: Option<String>) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/results", post(post_results))
        .with_state(CollectorState { tx, token })
}

/// Resolves when the process receives Ctrl-C (SIGINT).
async fn shutdown_signal() {
    // If signal registration fails we simply never shut down gracefully.
    let _ = tokio::signal::ctrl_c().await;
}

/// Runs the collector: accepts uploads and appends them as JSONL files
/// under `results_dir` using Hive-style partition directories
/// (`target=X/probe=Y/host=Z/date=YYYY-MM-DD/results.jsonl`).
///
/// A single writer task serializes appends (open-append-close per
/// record), so concurrent uploads never interleave partial lines. On
/// Ctrl-C the server stops accepting connections, the channel senders
/// are dropped, and the writer drains any buffered records before the
/// function returns.
pub async fn serve_collector(
    listener: TcpListener,
    results_dir: PathBuf,
    token: Option<String>,
) -> Result<(), CollectError> {
    let (tx, rx) = mpsc::channel::<ProbeRecord>(1024);
    let writer = tokio::spawn(sink::write_loop(results_dir, rx));
    info!("collector accepting results");
    // `tx` is moved into the router; once `serve` returns every sender
    // clone is dropped and the writer loop drains and exits.
    axum::serve(listener, router(tx, token)).with_graceful_shutdown(shutdown_signal()).await?;
    let _ = writer.await;
    Ok(())
}

/// Uploads probe records to a collector over plain HTTP/1.1.
///
/// A hand-rolled client keeps the agent dependency-free; the upload path
/// is not latency sensitive.
pub async fn upload_results(
    collector: SocketAddr,
    records: &[ProbeRecord],
    token: Option<&str>,
) -> Result<(), CollectError> {
    let body = serde_json::to_vec(records)?;
    let mut stream = TcpStream::connect(collector).await?;
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let head = format!(
        "POST /v1/results HTTP/1.1\r\nHost: {collector}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let status_line = response
        .split(|b| *b == b'\n')
        .next()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .unwrap_or_default();
    // Status code is the second whitespace-separated token, e.g.
    // "HTTP/1.1 202 Accepted".
    let code = status_line.split_whitespace().nth(1).unwrap_or_default();
    if code == "200" || code == "202" { Ok(()) } else { Err(CollectError::Upload(status_line)) }
}

/// Reads every `*.jsonl` file under `dir` (recursively) into records.
pub fn load_results_dir(dir: &std::path::Path) -> Result<Vec<ProbeRecord>, CollectError> {
    let mut records = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        if !current.exists() {
            continue;
        }
        for entry in std::fs::read_dir(&current)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                let content = std::fs::read_to_string(&path)?;
                for line in content.lines().filter(|l| !l.trim().is_empty()) {
                    records.push(serde_json::from_str::<ProbeRecord>(line)?);
                }
            }
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use common::{LatencySummary, ProbeKind, SourceMeta};

    use super::*;

    fn record(target: &str) -> ProbeRecord {
        ProbeRecord {
            target: target.to_string(),
            host: "127.0.0.1".to_string(),
            port: 1,
            probe: ProbeKind::TcpConnect,
            source: SourceMeta { hostname: "test".to_string(), ..Default::default() },
            summary: LatencySummary::empty(),
            finished_at: 1_700_000_000,
            resolved_ip: None,
        }
    }

    #[tokio::test]
    async fn collector_roundtrip() -> Result<(), CollectError> {
        let dir = std::env::temp_dir().join(format!("hft-hunter-test-{}", std::process::id()));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let results_dir = dir.clone();
        tokio::spawn(async move {
            let _ = serve_collector(listener, results_dir, None).await;
        });

        upload_results(addr, &[record("a"), record("b")], None).await?;
        // Give the writer task a moment to flush.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        let loaded = load_results_dir(&dir)?;
        assert_eq!(loaded.len(), 2);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn collector_rejects_bad_token() -> Result<(), CollectError> {
        let dir =
            std::env::temp_dir().join(format!("hft-hunter-test-bad-token-{}", std::process::id()));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let results_dir = dir.clone();
        tokio::spawn(async move {
            let _ = serve_collector(listener, results_dir, Some("secret".to_string())).await;
        });

        let denied = upload_results(addr, &[record("a")], None).await;
        assert!(matches!(denied, Err(CollectError::Upload(_))));

        upload_results(addr, &[record("a")], Some("secret")).await?;
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
