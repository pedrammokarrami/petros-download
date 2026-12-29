#![cfg(unix)]
//! FFmpeg merging test: yt-dlp reports separate video and audio streams and a
//! fake ffmpeg concatenates the two downloaded streams into one file.

use std::os::unix::fs::PermissionsExt;

use ude_sdk::{DownloadEngine, DownloadRequest, TaskStatus};
use ude_testkit::*;

#[test]
fn unused_placeholder() {}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merges_split_video_and_audio_with_ffmpeg() {
    let server = TestServer::start();
    let dir = temp_dir("media-merge");
    let video_size = 8 * 1024u64;
    let audio_size = 4 * 1024u64;
    let video = server.data_url(video_size, "");
    let audio = server.data_url(audio_size, &format!("start={video_size}"));

    let ytdlp = dir.join("fake-yt-dlp.sh");
    let ytdlp_body = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 2026.01.01; exit 0; fi\ncat <<'JSON'\n{{\"title\":\"Split Clip\",\"ext\":\"mp4\",\"formats\":[{{\"format_id\":\"137\",\"height\":1080,\"vcodec\":\"avc1\",\"acodec\":\"none\",\"url\":\"{video}\"}},{{\"format_id\":\"140\",\"vcodec\":\"none\",\"acodec\":\"mp4a\",\"filesize\":{audio_size},\"url\":\"{audio}\"}},{{\"format_id\":\"251\",\"vcodec\":\"none\",\"acodec\":\"opus\",\"filesize\":512,\"url\":\"{audio}\"}}]}}\nJSON\n"
    );
    std::fs::write(&ytdlp, ytdlp_body).unwrap();
    std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();

    let ffmpeg = dir.join("fake-ffmpeg.sh");
    let ffmpeg_body = "#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then echo \"ffmpeg fake 1.0\"; exit 0; fi\ninputs=\"\"\nprevious=\"\"\nlast=\"\"\nfor arg in \"$@\"; do\n  if [ \"$previous\" = \"-i\" ]; then inputs=\"$inputs $arg\"; fi\n  previous=\"$arg\"\n  last=\"$arg\"\ndone\nset -- $inputs\ncat \"$1\" \"$2\" > \"$last\"\n";
    std::fs::write(&ffmpeg, ffmpeg_body).unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::env::set_var("UDE_YTDLP", &ytdlp);
    std::env::set_var("UDE_FFMPEG", &ffmpeg);

    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let task = engine
        .download(DownloadRequest::new(server.url("/watch?v=1")).with_filename("merged.mkv"))
        .await
        .unwrap();
    let snapshot = task.wait().await.unwrap();
    assert_eq!(snapshot.status, TaskStatus::Completed, "{:?}", snapshot.error);
    // video bytes (pattern 0..8192) followed by audio bytes (8192..12288)
    assert_eq!(
        std::fs::read(dir.join("merged.mkv")).unwrap(),
        expected_bytes(video_size + audio_size)
    );
    engine.shutdown().await.unwrap();
}
