//! Integration tests for the HTTP/HTTPS download engine.
//!
//! Every test drives the public SDK against a real loopback HTTP server and
//! asserts on bytes on disk, not on internal state.

use std::time::{Duration, Instant};

use tokio::sync::broadcast;
use ude_sdk::{
    DownloadEngine, DownloadRequest, EngineConfig, Event, Priority, Progress, TaskSnapshot,
    TaskStatus,
};
use ude_testkit::*;

async fn wait_for_bytes(engine: &DownloadEngine, id: &str, threshold: u64) -> bool {
    for _ in 0..2000 {
        if let Some(snapshot) = engine.get_task(id).await {
            if snapshot.downloaded >= threshold {
                return true;
            }
            if snapshot.status.is_terminal() {
                return snapshot.downloaded >= threshold;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

/// Pause a task and wait until its byte counter and segments stopped moving,
/// which is when the runner has finished its last chunk and persisted state.
async fn settle(engine: &DownloadEngine, id: &str, expected: TaskStatus) -> TaskSnapshot {
    let mut last: Option<TaskSnapshot> = None;
    let mut stable = 0;
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let Some(snapshot) = engine.get_task(id).await else {
            break;
        };
        if snapshot.status == expected {
            match &last {
                Some(previous) if previous.downloaded == snapshot.downloaded => {
                    stable += 1;
                    if stable >= 3 {
                        return snapshot;
                    }
                }
                _ => stable = 0,
            }
        }
        last = Some(snapshot);
    }
    engine.get_task(id).await.expect("task still present")
}

async fn pause_and_settle(engine: &DownloadEngine, id: &str) -> TaskSnapshot {
    engine.pause(id).await.expect("pause");
    settle(engine, id, TaskStatus::Paused).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_http_file_and_verifies_sha256() {
    let server = TestServer::start();
    let dir = temp_dir("basic");
    let size = 512 * 1024u64;
    let expected = expected_bytes(size);
    let digest = sha256_hex(&expected);

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, ""))
                .with_filename("payload.bin")
                .with_checksum(format!("sha256:{digest}")),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.downloaded, size);
    assert_eq!(snapshot.total_size, Some(size));
    assert_eq!(snapshot.percentage(), 100.0);
    assert_eq!(std::fs::read(dir.join("payload.bin")).unwrap(), expected);
    assert!(!dir.join("payload.bin.part").exists());
    assert_eq!(snapshot.path.as_deref(), Some(dir.join("payload.bin").to_str().unwrap()));

    let report = task.verify().await.unwrap();
    assert!(report.matches);
    assert_eq!(report.algorithm, ude_integrity::Algorithm::Sha256);
    assert_eq!(report.bytes_hashed, size);

    let progress = task.progress().await.unwrap();
    assert_eq!(progress.percentage, 100.0);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_multiple_connections_and_work_stealing() {
    let server = TestServer::start();
    let dir = temp_dir("multi");
    let size = 4 * 1024 * 1024u64;
    let mut cfg = config(&dir);
    cfg.min_segment_size = 64 * 1024;

    let engine = DownloadEngine::create_with(cfg).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "chunk=16384"))
                .with_filename("big.bin")
                .with_connections(4),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.connections, 4);
    assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), expected_bytes(size));
    assert!(
        server.range_requests() >= 4,
        "expected several byte-range requests, saw {}",
        server.range_requests()
    );
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn falls_back_to_single_connection_when_server_ignores_ranges() {
    let server = TestServer::start();
    let dir = temp_dir("single");
    let size = 300 * 1024u64;

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "ranges=0"))
                .with_filename("single.bin")
                .with_connections(8),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.connections, 1);
    assert_eq!(snapshot.total_size, Some(size));
    assert_eq!(std::fs::read(dir.join("single.bin")).unwrap(), expected_bytes(size));
    assert_eq!(server.range_requests(), 0);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completes_when_server_sends_no_content_length() {
    let server = TestServer::start();
    let dir = temp_dir("unknown-length");
    let size = 200 * 1024u64;

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "ranges=0&no_length=1"))
                .with_filename("stream.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.total_size, None);
    assert_eq!(std::fs::read(dir.join("stream.bin")).unwrap(), expected_bytes(size));
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_an_empty_file() {
    let server = TestServer::start();
    let dir = temp_dir("empty");

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(server.data_url(0, "")).with_filename("empty.bin"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(std::fs::read(dir.join("empty.bin")).unwrap().len(), 0);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_and_resume_completes_the_file() {
    let server = TestServer::start();
    let dir = temp_dir("pause-resume");
    let size = 2 * 1024 * 1024u64;
    let url = server.data_url(size, "chunk=16384&delay_ms=8");

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(url).with_filename("pausable.bin"))
        .await
        .unwrap();
    assert!(wait_for_bytes(&engine, &task.id, 128 * 1024).await, "no progress before pause");

    let paused = pause_and_settle(&engine, &task.id).await;
    assert_eq!(paused.status, TaskStatus::Paused);
    assert!(paused.downloaded > 0 && paused.downloaded < size, "downloaded {}", paused.downloaded);
    assert!(dir.join("pausable.bin.part").exists());
    assert!(!dir.join("pausable.bin").exists());

    task.resume().await.unwrap();
    let done = task.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Completed, "{:?}", done.error);
    assert_eq!(std::fs::read(dir.join("pausable.bin")).unwrap(), expected_bytes(size));
    assert!(!dir.join("pausable.bin.part").exists());
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumes_after_engine_restart() {
    let server = TestServer::start();
    let dir = temp_dir("restart");
    let size = 2 * 1024 * 1024u64;
    let url = server.data_url(size, "chunk=16384&delay_ms=8");
    let db = dir.join("state.sqlite");

    let cfg = config(&dir).with_db(&db);
    let engine = DownloadEngine::create_with(cfg.clone()).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(url).with_filename("resumed.bin"))
        .await
        .unwrap();
    let id = task.id.clone();
    assert!(wait_for_bytes(&engine, &id, 128 * 1024).await, "no progress before pause");
    let paused = pause_and_settle(&engine, &id).await;
    assert_eq!(paused.status, TaskStatus::Paused);
    let before = paused.downloaded;
    assert!(before > 0 && before < size);
    engine.shutdown().await.unwrap();
    drop(engine);

    // A fresh engine on the same database behaves like a restarted process.
    let engine2 = DownloadEngine::create_with(cfg).await.unwrap();
    let restored = engine2.get_task(&id).await.unwrap();
    assert_eq!(restored.status, TaskStatus::Paused);
    assert!(
        restored.downloaded <= before && restored.downloaded + 256 * 1024 >= before,
        "persisted {} vs observed {}",
        restored.downloaded,
        before
    );

    engine2.resume(&id).await.unwrap();
    let done = engine2.wait(&id).await.unwrap();
    assert_eq!(done.status, TaskStatus::Completed, "{:?}", done.error);
    assert_eq!(std::fs::read(dir.join("resumed.bin")).unwrap(), expected_bytes(size));
    engine2.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_wrong_checksum_and_does_not_finalize_the_file() {
    let server = TestServer::start();
    let dir = temp_dir("bad-checksum");
    let size = 256 * 1024u64;
    let good = sha256_hex(&expected_bytes(size));
    let bad = flip_first_hex_digit(&good);

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, ""))
                .with_filename("bad.bin")
                .with_checksum(format!("sha256:{bad}")),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Failed);
    let error = snapshot.error.unwrap_or_default();
    assert!(error.contains("integrity check failed"), "{error}");
    assert!(error.contains(&bad), "{error}");
    assert!(!dir.join("bad.bin").exists());
    assert!(dir.join("bad.bin.part").exists());
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follows_redirects_and_rejects_private_targets_by_default() {
    let server = TestServer::start();
    let dir = temp_dir("redirect");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.url("/redirect?to=/file/2048")).with_filename("redirected.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(std::fs::read(dir.join("redirected.bin")).unwrap(), expected_bytes(2048));
    engine.shutdown().await.unwrap();

    // Secure default: loopback and private addresses are refused.
    let strict = DownloadEngine::create_with(EngineConfig::default().with_download_dir(&dir))
        .await
        .unwrap();
    let error = strict
        .download(DownloadRequest::new(server.data_url(1024, "")))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("blocked host"), "{error}");
    assert!(error.contains("non-public"), "{error}");
    strict.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requires_authentication_when_the_server_asks() {
    let server = TestServer::start();
    let dir = temp_dir("auth");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(2048, "auth=1")).with_filename("auth.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Failed);
    let error = snapshot.error.unwrap_or_default();
    assert!(error.contains("401"), "{error}");
    assert!(error.contains("authentication required"), "{error}");
    assert!(!dir.join("auth.bin").exists());
    engine.shutdown().await.unwrap();

    let mut cfg = config(&dir);
    cfg.net.username = Some("user".to_string());
    cfg.net.password = Some("pass".to_string());
    let authed = DownloadEngine::create_with(cfg).await.unwrap();
    let task = authed
        .download(
            DownloadRequest::new(server.data_url(2048, "auth=1")).with_filename("auth.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(std::fs::read(dir.join("auth.bin")).unwrap(), expected_bytes(2048));
    authed.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explains_unsupported_protocols() {
    let dir = temp_dir("protocol");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let error = engine
        .download(DownloadRequest::new("ftp://example.com/archive.zip"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("ftp"), "{error}");
    assert!(error.contains("expected http or https"), "{error}");
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_malicious_urls_and_hostile_filenames() {
    let server = TestServer::start();
    let dir = temp_dir("hostile");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();

    let error = engine
        .download(DownloadRequest::new("file:///etc/passwd"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("file"), "{error}");

    let escape_name = format!("../../escape-{}.txt", std::process::id());
    let sanitized = format!("escape-{}.txt", std::process::id());
    let task = engine
        .download(DownloadRequest::new(server.data_url(4096, "")).with_filename(&escape_name))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.filename, sanitized);
    assert!(dir.join(&sanitized).exists());
    assert!(!dir.parent().unwrap().join(&sanitized).exists());
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detects_duplicate_downloads() {
    let server = TestServer::start();
    let dir = temp_dir("duplicate");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let url = server.data_url(64 * 1024, "");
    let a = engine
        .download(DownloadRequest::new(url.clone()).with_filename("dup.bin"))
        .await
        .unwrap();
    let b = engine
        .download(DownloadRequest::new(url).with_filename("dup.bin"))
        .await
        .unwrap();
    assert_eq!(a.id, b.id);
    let _ = a.wait().await.unwrap();
    assert_eq!(engine.list_tasks().await.len(), 1);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_one_task_at_a_time_by_priority() {
    let server = TestServer::start();
    let dir = temp_dir("priority");
    let mut cfg = config(&dir);
    cfg.max_concurrent_tasks = 1;
    let engine = DownloadEngine::create_with(cfg).await.unwrap();
    let mut events = engine.subscribe();

    let completed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = completed.clone();
    let collector = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::Updated(snapshot)) if snapshot.status == TaskStatus::Completed => {
                    let mut list = sink.lock().unwrap();
                    list.push(snapshot.id.clone());
                    if list.len() >= 3 {
                        return;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });

    let slow = "chunk=16384&delay_ms=6";
    let size = 256 * 1024u64;
    let first = engine
        .download(
            DownloadRequest::new(server.data_url(size, slow))
                .with_filename("low.bin")
                .with_priority(Priority::Low),
        )
        .await
        .unwrap();
    let mut started = false;
    for _ in 0..400 {
        if let Some(s) = engine.get_task(&first.id).await {
            if s.status == TaskStatus::Active {
                started = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(started, "first task never started");

    let second = engine
        .download(
            DownloadRequest::new(server.data_url(size, slow))
                .with_filename("normal.bin")
                .with_priority(Priority::Normal),
        )
        .await
        .unwrap();
    let third = engine
        .download(
            DownloadRequest::new(server.data_url(size, slow))
                .with_filename("high.bin")
                .with_priority(Priority::High),
        )
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(30), collector)
        .await
        .expect("priority tasks did not finish in time")
        .unwrap();
    let order = completed.lock().unwrap().clone();
    assert_eq!(
        order,
        vec![first.id.clone(), third.id.clone(), second.id.clone()],
        "unexpected completion order {order:?}"
    );
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_and_deletes_tasks() {
    let server = TestServer::start();
    let dir = temp_dir("cancel");
    let size = 2 * 1024 * 1024u64;
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "chunk=16384&delay_ms=8"))
                .with_filename("canceled.bin"),
        )
        .await
        .unwrap();
    assert!(wait_for_bytes(&engine, &task.id, 64 * 1024).await);

    task.cancel().await.unwrap();
    let snapshot = settle(&engine, &task.id, TaskStatus::Canceled).await;
    assert_eq!(snapshot.status, TaskStatus::Canceled);
    assert!(!dir.join("canceled.bin").exists());
    assert!(dir.join("canceled.bin.part").exists());

    task.delete(true).await.unwrap();
    assert!(engine.get_task(&task.id).await.is_none());
    assert!(!dir.join("canceled.bin.part").exists());
    assert!(engine.list_tasks().await.is_empty());
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_server_errors_clearly() {
    let server = TestServer::start();
    let dir = temp_dir("server-error");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(1024, "status=404")).with_filename("missing.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Failed);
    let error = snapshot.error.unwrap_or_default();
    assert!(error.contains("404"), "{error}");
    assert!(error.contains("not found"), "{error}");
    assert!(!dir.join("missing.bin").exists());

    // A failed task can be requeued (it will fail again, but cleanly).
    task.retry().await.unwrap();
    let again = task.wait().await.unwrap();
    assert_eq!(again.status, TaskStatus::Failed);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_after_a_dropped_connection() {
    let server = TestServer::start();
    let dir = temp_dir("retry");
    let size = 1024 * 1024u64;
    let mut cfg = config(&dir);
    cfg.min_segment_size = 64 * 1024;
    let engine = DownloadEngine::create_with(cfg).await.unwrap();
    server.set_drop_budget(1);

    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "drop=1"))
                .with_filename("flaky.bin")
                .with_connections(2),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(std::fs::read(dir.join("flaky.bin")).unwrap(), expected_bytes(size));
    assert!(server.requests() >= 3, "expected a retry on the wire");
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn throttles_to_the_bandwidth_limit() {
    let server = TestServer::start();
    let dir = temp_dir("throttle");
    let size = 512 * 1024u64;
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    engine.set_bandwidth_limit(Some(256 * 1024));

    let started = Instant::now();
    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "")).with_filename("limited.bin"),
        )
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert!(
        elapsed >= Duration::from_millis(1500),
        "512 KiB at 256 KiB/s finished in {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(20), "took too long: {elapsed:?}");
    assert_eq!(std::fs::read(dir.join("limited.bin")).unwrap(), expected_bytes(size));
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emits_progress_events_with_real_byte_counts() {
    let server = TestServer::start();
    let dir = temp_dir("events");
    let size = 512 * 1024u64;
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    engine.set_bandwidth_limit(Some(256 * 1024));
    let mut events = engine.subscribe();

    let task = engine
        .download(
            DownloadRequest::new(server.data_url(size, "")).with_filename("events.bin"),
        )
        .await
        .unwrap();
    let mut seen: Vec<Progress> = Vec::new();
    let snapshot = loop {
        tokio::select! {
            message = events.recv() => {
                if let Ok(Event::Progress { id, progress }) = message {
                    if id == task.id {
                        seen.push(progress);
                    }
                }
            }
            done = task.wait() => break done.unwrap(),
        }
    };
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert!(seen.len() >= 3, "expected several progress events, saw {}", seen.len());
    let mut last = 0u64;
    for progress in &seen {
        assert!(progress.downloaded >= last, "progress went backwards");
        assert!(progress.downloaded <= size);
        assert!(progress.percentage <= 100.0);
        last = progress.downloaded;
    }
    assert_eq!(snapshot.percentage(), 100.0);
    engine.shutdown().await.unwrap();
}
