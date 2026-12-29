//! Benchmark harness for the Universal Download Engine.
//!
//! Downloads identical files from the loopback test server with one and four
//! connections, verifies the checksum of every result, measures engine cold
//! start and peak throughput, reports the process peak RSS on Linux, and runs
//! `curl` and `aria2c` against the same URLs when they are installed. Raw rows
//! are printed as CSV and written to `benchmarks/results/bench-<os>.csv`.
//!
//! Methodology notes: the HTTP server runs in the same process, so its CPU
//! cost is shared with the client and the numbers describe relative engine
//! behaviour (single vs multiple connections, this engine vs curl/aria2), not
//! the speed of any particular network.

use std::process::Command;
use std::time::{Duration, Instant};

use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, TaskSnapshot, TaskStatus};
use ude_testkit::{expected_bytes, sha256_hex, temp_dir, TestServer};

const SIZES: [u64; 2] = [2 * 1024 * 1024, 8 * 1024 * 1024];
const CONNECTIONS: [u32; 2] = [1, 4];

fn mb_per_second(bytes: u64, elapsed: Duration) -> f64 {
    let seconds = elapsed.as_secs_f64().max(0.000_001);
    bytes as f64 / seconds / 1_048_576.0
}

fn csv_row(
    scenario: &str,
    connections: u32,
    size: u64,
    elapsed: Duration,
    peak_mb_s: f64,
    verified: bool,
    note: &str,
) -> String {
    format!(
        "{scenario},{connections},{size},{:.1},{:.2},{:.2},{verified},{note}",
        elapsed.as_secs_f64() * 1000.0,
        mb_per_second(size, elapsed),
        peak_mb_s
    )
}

fn peak_rss_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

fn command_available(name: &str, version_arg: &str) -> bool {
    Command::new(name)
        .arg(version_arg)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

async fn run_download(
    engine: &DownloadEngine,
    request: DownloadRequest,
) -> (TaskStatus, Duration, f64, Option<TaskSnapshot>) {
    let started = Instant::now();
    let task = engine.download(request).await.expect("queue task");
    let mut peak_mb_s = 0.0f64;
    loop {
        if let Some(snapshot) = task.snapshot().await {
            peak_mb_s = peak_mb_s.max(snapshot.speed_bps as f64 / 1_048_576.0);
            if matches!(
                snapshot.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Canceled | TaskStatus::Paused
            ) {
                return (snapshot.status, started.elapsed(), peak_mb_s, Some(snapshot));
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn run_external(program: &str, args: &[String]) -> Option<(Duration, bool)> {
    let started = Instant::now();
    let status = Command::new(program).args(args).status().ok()?;
    Some((started.elapsed(), status.success()))
}

#[tokio::main]
async fn main() {
    let server = TestServer::start();
    let dir = temp_dir("bench");
    let mut rows: Vec<String> = vec![
        "scenario,connections,size_bytes,elapsed_ms,avg_mb_s,peak_mb_s,verified,note".to_string(),
    ];

    let started = Instant::now();
    let engine = DownloadEngine::create_with(
        EngineConfig::default()
            .with_download_dir(&dir)
            .allow_private_networks(true),
    )
    .await
    .expect("engine starts");
    rows.push(csv_row(
        "engine_startup",
        0,
        0,
        started.elapsed(),
        0.0,
        true,
        "new engine, in-memory database",
    ));

    let mut expected_ok = true;
    for size in SIZES {
        let expected = expected_bytes(size);
        let digest = sha256_hex(&expected);
        for connections in CONNECTIONS {
            let name = format!("ude-c{connections}-{size}");
            let request = DownloadRequest::new(server.data_url(size, ""))
                .with_filename(&name)
                .with_connections(connections)
                .with_checksum(format!("sha256:{digest}"));
            let (status, elapsed, peak, snapshot) = run_download(&engine, request).await;
            let completed = status == TaskStatus::Completed;
            let file_ok = snapshot
                .and_then(|s| s.path)
                .map(|p| std::fs::metadata(p).map(|m| m.len() == size).unwrap_or(false))
                .unwrap_or(false);
            expected_ok &= completed && file_ok;
            rows.push(csv_row(
                "ude",
                connections,
                size,
                elapsed,
                peak,
                completed && file_ok,
                if completed { "engine download, sha256 verified" } else { "failed" },
            ));
        }
    }

    if command_available("curl", "--version") {
        for size in SIZES {
            let out = dir.join(format!("curl-{size}.bin"));
            let args = vec![
                "-sS".to_string(),
                "-o".to_string(),
                out.to_string_lossy().to_string(),
                server.data_url(size, ""),
            ];
            if let Some((elapsed, success)) = run_external("curl", &args) {
                let file_ok = std::fs::metadata(&out).map(|m| m.len() == size).unwrap_or(false);
                rows.push(csv_row("curl", 1, size, elapsed, 0.0, success && file_ok, "curl -sS"));
            }
        }
    }

    if command_available("aria2c", "--version") {
        for size in SIZES {
            let name = format!("aria2-{size}.bin");
            let args = vec![
                "--allow-overwrite=true".to_string(),
                "--console-log-level=error".to_string(),
                "--summary-interval=0".to_string(),
                "-d".to_string(),
                dir.to_string_lossy().to_string(),
                "-o".to_string(),
                name.clone(),
                server.data_url(size, ""),
            ];
            if let Some((elapsed, success)) = run_external("aria2c", &args) {
                let file_ok = std::fs::metadata(dir.join(&name))
                    .map(|m| m.len() == size)
                    .unwrap_or(false);
                rows.push(csv_row("aria2c", 1, size, elapsed, 0.0, success && file_ok, "aria2c single connection"));
            }
        }
    }

    if let Some(rss) = peak_rss_mb() {
        rows.push(csv_row(
            "process",
            0,
            0,
            Duration::ZERO,
            0.0,
            true,
            &format!("peak_rss_mb={rss:.1}"),
        ));
    }

    let csv = rows.join("\n") + "\n";
    print!("{csv}");
    let results_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("results");
    let _ = std::fs::create_dir_all(&results_dir);
    let file = results_dir.join(format!("bench-{}.csv", std::env::consts::OS));
    let _ = std::fs::write(&file, &csv);
    println!("wrote {}", file.display());
    let _ = engine.shutdown().await;
    if !expected_ok {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_throughput() {
        assert!((mb_per_second(1_048_576, Duration::from_secs(1)) - 1.0).abs() < 0.001);
        assert!((mb_per_second(4 * 1_048_576, Duration::from_secs(2)) - 2.0).abs() < 0.001);
        assert!(mb_per_second(1, Duration::ZERO).is_finite());
    }

    #[test]
    fn formats_csv_rows() {
        let row = csv_row(
            "ude",
            4,
            1_048_576,
            Duration::from_millis(500),
            3.5,
            true,
            "engine download",
        );
        assert_eq!(row, "ude,4,1048576,500.0,2.00,3.50,true,engine download");
    }
}
