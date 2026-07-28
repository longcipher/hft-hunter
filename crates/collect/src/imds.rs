//! EC2 instance metadata via IMDSv2 (token + metadata reads).
//!
//! Uses a hand-rolled HTTP/1.1 client against the link-local metadata
//! endpoint. All lookups fail soft: off-EC2 machines get a [`SourceMeta`]
//! with only the hostname filled in.

use std::time::Duration;

use common::SourceMeta;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    time::timeout,
};

const IMDS_ADDR: &str = "169.254.169.254:80";
const IMDS_TIMEOUT: Duration = Duration::from_secs(2);

async fn http_request(request: String) -> Option<String> {
    let mut stream = timeout(IMDS_TIMEOUT, TcpStream::connect(IMDS_ADDR)).await.ok()?.ok()?;
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    timeout(IMDS_TIMEOUT, stream.read_to_end(&mut response)).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n")?;
    (head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200"))
        .then(|| body.trim().to_string())
}

async fn fetch_token() -> Option<String> {
    http_request(
        "PUT /latest/api/token HTTP/1.1\r\nHost: 169.254.169.254\r\n\
         X-aws-ec2-metadata-token-ttl-seconds: 60\r\nContent-Length: 0\r\n\
         Connection: close\r\n\r\n"
            .to_string(),
    )
    .await
}

async fn fetch_meta(token: &str, path: &str) -> Option<String> {
    http_request(format!(
        "GET /latest/meta-data/{path} HTTP/1.1\r\nHost: 169.254.169.254\r\n\
         X-aws-ec2-metadata-token: {token}\r\nConnection: close\r\n\r\n"
    ))
    .await
}

fn local_hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Collects [`SourceMeta`] for this machine.
///
/// On EC2 the instance id, type, AZ name and AZ id are fetched through
/// IMDSv2; elsewhere only the hostname is populated.
pub async fn source_meta() -> SourceMeta {
    let mut meta = SourceMeta { hostname: local_hostname(), ..Default::default() };
    let Some(token) = fetch_token().await else {
        return meta;
    };
    meta.instance_id = fetch_meta(&token, "instance-id").await;
    meta.instance_type = fetch_meta(&token, "instance-type").await;
    meta.az = fetch_meta(&token, "placement/availability-zone").await;
    meta.az_id = fetch_meta(&token, "placement/availability-zone-id").await;
    meta.placement_group = fetch_meta(&token, "placement/group-name").await;
    if meta.hostname == "unknown" &&
        let Some(id) = &meta.instance_id
    {
        meta.hostname = id.clone();
    }
    meta
}
