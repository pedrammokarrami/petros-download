//! HLS and MPEG-DASH adapter tests against the loopback test server.

use ude_sdk::{DownloadEngine, DownloadRequest, TaskStatus};
use ude_testkit::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_hls_playlist_into_one_file() {
    let server = TestServer::start();
    let dir = temp_dir("hls");
    let segments = 3u64;
    let seg_size = 4096u64;
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(server.hls_url(segments, seg_size)).with_filename("video.ts"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(
        std::fs::read(dir.join("video.ts")).unwrap(),
        expected_bytes(segments * seg_size)
    );
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_master_playlist_uses_the_highest_bandwidth_variant() {
    let server = TestServer::start();
    let dir = temp_dir("hls-master");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(server.hls_master_url(3, 4096)).with_filename("master.ts"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    // The high-bandwidth variant is 3 x 4096 bytes; the low one is 2 x 64.
    assert_eq!(std::fs::read(dir.join("master.ts")).unwrap(), expected_bytes(3 * 4096));
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_hls_and_dash_outputs_after_the_manifest() {
    let server = TestServer::start();
    let dir = temp_dir("stream-names");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let hls = engine
        .download(DownloadRequest::new(server.hls_url(1, 1024)))
        .await
        .unwrap();
    let snapshot = hls.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.filename, "playlist.ts");
    assert!(dir.join("playlist.ts").exists());

    let dash = engine
        .download(DownloadRequest::new(server.dash_url(2, 1024)))
        .await
        .unwrap();
    let snapshot = dash.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(snapshot.filename, "manifest.mp4");
    let mut expected = DASH_INIT_BYTES.to_vec();
    expected.extend_from_slice(&expected_bytes(2 * 1024));
    assert_eq!(std::fs::read(dir.join("manifest.mp4")).unwrap(), expected);
    engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_live_hls_playlists_as_unsupported() {
    let server = TestServer::start();
    let dir = temp_dir("hls-live");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(server.hls_live_url(2, 1024)).with_filename("live.ts"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Failed);
    let error = snapshot.error.unwrap_or_default();
    assert!(error.contains("live HLS"), "{error}");
    assert!(!dir.join("live.ts").exists());
    engine.shutdown().await.unwrap();
}
