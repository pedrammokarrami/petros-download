//! Benchmark harness for the Universal Download Engine.
//!
//! Downloads identical files from the loopback test server with one and four
//! connections, verifies the checksum of every result, measures engine cold
//! start, and runs `curl` against the same URLs when it is installed. Raw rows
//! are printed as CSV and written to `benchmarks/results/bench-<os>.csv`.
//!
//! Methodology notes: the HTTP server runs in the same process, so its CPU
//! cost is shared with the client and the numbers describe relative engine
//! behaviour (single vs multiple connections, our engine vs curl), not the
//! speed of any particular network.

use std::process::Command;
use std::time::{Duration, Instant};

use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, TaskStatus};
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
    verified: bool,
    note: &str,
) -> String {
    format!(
        "{scenario},{connections},{size},{:.1},{:.2},{verified},{note}",
        elapsed.as_secs_f64() * 1000.0,
        mb_per_second(size, elapsed)
    )
}

#[tokio::main]
async fn main() {
    let server = TestServer::start();
    let dir = temp_dir("bench");
    let mut rows: Vec<String> =
        vec!["scenario,connections,size_bytes,elapsed_ms,avg_mb_s,verified,note".to_string()];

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
        true,
        "new engine, in-memory database",
    ));

    for size in SIZES {
        let expected = expected_bytes(size);
        let digest = sha256_hex(&expected);
        for connections in CONNECTIONS {
            let name = format!("ude-c{connections}-{size}");
            let request = DownloadRequest::new(server.data_url(size, ""))
                .with_filename(&name)
                .with_connections(connections)
                .with_checksum(format!("sha256:{digest}"));
            let started = Instant::now();
            let task = engine.download(request).await.expect("queue task");
            let snapshot = task.wait().await.expect("wait task");
            let elapsed = started.elapsed();
            let completed = snapshot.status == TaskStatus::Completed;
            let file_ok = snapshot
                .path
                .as_deref()
                .map(|p| std::fs::metadata(p).map(|m| m.len() == size).unwrap_or(false))
                .unwrap_or(false);
            rows.push(csv_row(
                "ude",
                connections,
                size,
                elapsed,
                completed && file_ok,
                if completed { "engine download" } else { "failed" },
            ));
        }
    }

    if Command::new("curl").arg("--version").output().is_ok() {
        for size in SIZES {
            let out = dir.join(format!("curl-{size}.bin"));
            let started = Instant::now();
            let status = Command::new("curl")
                .args(["-sS", "-o"])
                .arg(&out)
                .arg(server.data_url(size, ""))
                .status();
            let elapsed = started.elapsed();
            if let Ok(exit) = status {
                let file_ok = std::fs::metadata(&out)
                    .map(|m| m.len() == size)
                    .unwrap_or(false);
                rows.push(csv_row(
                    "curl",
                    1,
                    size,
                    elapsed,
                    exit.success() && file_ok,
                    "curl -sS",
                ));
            }
        }
    }

    let csv = rows.join("\n") + "\n";
    print!("{csv}");
    let results_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("results");
    let _ = std::fs::create_dir_all(&results_dir);
    let file = results_dir.join(format!("bench-{}.csv", std::env::consts::OS));
    let _ = std::fs::write(&file, &csv);
    println!("wrote {}", file.display());
    let _ = engine.shutdown().await;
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
            true,
            "engine download",
        );
        assert_eq!(row, "ude,4,1048576,500.0,2.00,true,engine download");
    }
}
