//! Single-writer JSONL sink with Hive-style partition directories.

use std::path::{Path, PathBuf};

use common::ProbeRecord;
use tokio::{io::AsyncWriteExt as _, sync::mpsc};
use tracing::{error, warn};

/// Converts days since the Unix epoch to a civil `(year, month, day)`.
///
/// Implements Howard Hinnant's `civil_from_days` algorithm.
const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn date_partition(unix_seconds: u64) -> String {
    let (y, m, d) = civil_from_days(i64::try_from(unix_seconds / 86_400).unwrap_or(0));
    format!("{y:04}-{m:02}-{d:02}")
}

fn sanitize(component: &str) -> String {
    component
        .chars()
        .map(
            |c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }
            },
        )
        .collect()
}

/// Computes the partitioned JSONL path for a record:
/// `target=X/probe=Y/host=Z/date=YYYY-MM-DD/results.jsonl`.
#[must_use]
pub fn partition_path(base: &Path, record: &ProbeRecord) -> PathBuf {
    base.join(format!("target={}", sanitize(&record.target)))
        .join(format!("probe={}", record.probe))
        .join(format!("host={}", sanitize(&record.source.hostname)))
        .join(format!("date={}", date_partition(record.finished_at)))
        .join("results.jsonl")
}

/// Consumes records from the channel and appends them as JSONL lines.
pub(crate) async fn write_loop(base: PathBuf, mut rx: mpsc::Receiver<ProbeRecord>) {
    while let Some(record) = rx.recv().await {
        let path = partition_path(&base, &record);
        if let Err(e) = append_record(&path, &record).await {
            error!(error = %e, path = %path.display(), "failed to persist record");
        }
    }
    warn!("collector sink channel closed");
}

async fn append_record(path: &Path, record: &ProbeRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await?;
    file.write_all(&line).await?;
    file.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_are_correct() {
        // 2023-11-14T22:13:20Z == 1700000000 seconds.
        assert_eq!(date_partition(1_700_000_000), "2023-11-14");
        assert_eq!(date_partition(0), "1970-01-01");
    }

    #[test]
    fn sanitize_replaces_separators() {
        assert_eq!(sanitize("a/b:c"), "a_b_c");
    }
}
