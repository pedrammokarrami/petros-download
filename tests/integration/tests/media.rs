#![cfg(unix)]
//! yt-dlp media extraction test: a fake `yt-dlp` reports a direct media URL
//! for a page URL that the test server does not serve itself.

use std::os::unix::fs::PermissionsExt;

use ude_sdk::{DownloadEngine, DownloadRequest, TaskStatus};
use ude_testkit::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extracts_media_pages_through_an_external_yt_dlp_process() {
    let server = TestServer::start();
    let dir = temp_dir("media");
    let size = 128 * 1024u64;
    let direct = server.data_url(size, "");
    let script = dir.join("fake-yt-dlp.sh");
    let body = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 2026.01.01; exit 0; fi\ncat <<'JSON'\n{{\"title\":\"Fake Clip\",\"ext\":\"mp4\",\"formats\":[{{\"format_id\":\"18\",\"height\":360,\"vcodec\":\"avc1\",\"acodec\":\"mp4a\",\"url\":\"{direct}\",\"filesize\":{size}}},{{\"format_id\":\"137\",\"height\":1080,\"vcodec\":\"avc1\",\"acodec\":\"none\",\"url\":\"{direct}\"}}]}}\nJSON\n"
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("UDE_YTDLP", &script);

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    // `/watch` has no file extension, so the media adapter handles it: yt-dlp
    // reports the direct media URL and the bytes are fetched from there.
    let task = engine
        .download(DownloadRequest::new(server.url("/watch?v=1")).with_filename("clip.mp4"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    assert_eq!(std::fs::read(dir.join("clip.mp4")).unwrap(), expected_bytes(size));
    engine.shutdown().await.unwrap();
}
