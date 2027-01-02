//! Optional media extraction through external `yt-dlp` and `ffmpeg` processes.
//!
//! When `yt-dlp` is installed (or `UDE_YTDLP` points at it) this adapter
//! handles page-like URLs: it asks yt-dlp for the available formats, picks the
//! best single-file format (highest resolution with both video and audio, or
//! the best audio-only one) and downloads the reported media URL through the
//! same HTTP adapter. When only separate video and audio streams exist and
//! `ffmpeg` is available (`UDE_FFMPEG` overrides it), both are downloaded and
//! merged into one Matroska file with `-c copy` (no re-encode). Every failure
//! falls back to a plain HTTP download instead of failing the task.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt};
use serde_json::Value;
use url::Url;
use ude_net::{ByteStream, Fetched, HttpClient, NetError};
use ude_security::sanitize_filename;

use crate::{ProbeInfo, ProtocolAdapter, ProtocolError};

/// Environment variable that overrides the yt-dlp executable.
pub const YTDLP_ENV: &str = "UDE_YTDLP";
/// Extra arguments appended to every yt-dlp call, for example
/// `--js-runtimes deno` (needed by YouTube's 2026 challenges, yt-dlp-ejs) or
/// `--extractor-args youtube:player_client=web` when a PO-token provider is
/// installed for yt-dlp.
pub const YTDLP_ARGS_ENV: &str = "UDE_YTDLP_ARGS";
/// Environment variable that overrides the ffmpeg executable.
pub const FFMPEG_ENV: &str = "UDE_FFMPEG";

pub struct MediaAdapter {
    client: Arc<HttpClient>,
    binary: PathBuf,
    ffmpeg: Option<PathBuf>,
}

fn find_binary(env: &str, default: &str, version_arg: &str) -> Option<PathBuf> {
    let binary = std::env::var_os(env)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default));
    let works = Command::new(&binary)
        .arg(version_arg)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    works.then_some(binary)
}

impl MediaAdapter {
    /// Returns an adapter only when the yt-dlp binary actually runs.
    pub fn detect(client: Arc<HttpClient>) -> Option<Self> {
        let binary = find_binary(YTDLP_ENV, "yt-dlp", "--version")?;
        let ffmpeg = find_binary(FFMPEG_ENV, "ffmpeg", "-version");
        Some(Self {
            client,
            binary,
            ffmpeg,
        })
    }

    async fn extract(&self, url: &Url) -> Result<ResolvedMedia, ProtocolError> {
        let binary = self.binary.clone();
        let target = url.to_string();
        let extra_args = std::env::var(YTDLP_ARGS_ENV).unwrap_or_default();
        let output = tokio::task::spawn_blocking(move || {
            let mut command = Command::new(binary);
            command.args(["-J", "--no-playlist", "--no-warnings"]);
            for arg in extra_args.split_whitespace() {
                command.arg(arg);
            }
            command.arg(&target);
            command.output()
        })
        .await
        .map_err(|e| ProtocolError::UnsupportedResource(format!("yt-dlp task failed: {e}")))?;
        let output = output.map_err(|e| {
            ProtocolError::UnsupportedResource(format!("yt-dlp could not be run: {e}"))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("yt-dlp failed")
                .trim()
                .to_string();
            return Err(ProtocolError::UnsupportedResource(format!(
                "media extraction failed: {line}"
            )));
        }
        let info: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
            ProtocolError::UnsupportedResource(format!("yt-dlp returned invalid JSON: {e}"))
        })?;
        let title = info.get("title").and_then(|v| v.as_str()).unwrap_or("media");
        let ext = info.get("ext").and_then(|v| v.as_str()).unwrap_or("mp4");
        let formats = info
            .get("formats")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut combined: Option<(u64, String)> = None;
        let mut video_only: Option<(u64, String)> = None;
        let mut audio_only: Option<(u64, String)> = None;
        for format in &formats {
            let Some(link) = format.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let vcodec = format.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
            let acodec = format.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
            let height = format.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
            let size = format
                .get("filesize")
                .and_then(|v| v.as_u64())
                .or_else(|| format.get("filesize_approx").and_then(|v| v.as_u64()))
                .unwrap_or(0);
            if vcodec != "none" && acodec != "none" {
                if combined.as_ref().map(|(h, _)| height > *h).unwrap_or(true) {
                    combined = Some((height, link.to_string()));
                }
            } else if vcodec != "none" {
                if video_only.as_ref().map(|(h, _)| height > *h).unwrap_or(true) {
                    video_only = Some((height, link.to_string()));
                }
            } else if acodec != "none" && audio_only.as_ref().map(|(s, _)| size > *s).unwrap_or(true)
            {
                audio_only = Some((size, link.to_string()));
            }
        }

        if let Some((_, link)) = combined {
            return Ok(ResolvedMedia {
                url: parse_media_url(&link)?,
                audio: None,
                filename: sanitize_filename(&format!("{title}.{ext}")),
            });
        }
        let (_, video_link) = video_only.ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "yt-dlp reported no downloadable video format".to_string(),
            )
        })?;
        let (_, audio_link) = audio_only.ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "yt-dlp reported only a video stream without audio".to_string(),
            )
        })?;
        if self.ffmpeg.is_none() {
            return Err(ProtocolError::UnsupportedResource(
                "yt-dlp returned separate video and audio streams and FFmpeg was not found to merge them".to_string(),
            ));
        }
        Ok(ResolvedMedia {
            url: parse_media_url(&video_link)?,
            audio: Some(parse_media_url(&audio_link)?),
            filename: sanitize_filename(&format!("{title}.mkv")),
        })
    }

    async fn merge(&self, video: &Url, audio: &Url) -> Result<PathBuf, ProtocolError> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir();
        let video_path = dir.join(format!("ude-media-{stamp}-v.bin"));
        let audio_path = dir.join(format!("ude-media-{stamp}-a.bin"));
        let merged_path = dir.join(format!("ude-media-{stamp}-merged.mkv"));
        download_to(&self.client, video, &video_path).await?;
        download_to(&self.client, audio, &audio_path).await?;

        let ffmpeg = self
            .ffmpeg
            .clone()
            .ok_or_else(|| ProtocolError::UnsupportedResource("FFmpeg is not available".to_string()))?;
        let v = video_path.clone();
        let a = audio_path.clone();
        let out = merged_path.clone();
        let status = tokio::task::spawn_blocking(move || {
            Command::new(ffmpeg)
                .args(["-y", "-loglevel", "error", "-i"])
                .arg(&v)
                .arg("-i")
                .arg(&a)
                .args(["-c", "copy"])
                .arg(&out)
                .output()
        })
        .await
        .map_err(|e| ProtocolError::UnsupportedResource(format!("ffmpeg task failed: {e}")))?;
        let _ = std::fs::remove_file(&video_path);
        let _ = std::fs::remove_file(&audio_path);
        let status =
            status.map_err(|e| ProtocolError::UnsupportedResource(format!("ffmpeg could not be run: {e}")))?;
        if !status.status.success() {
            let stderr = String::from_utf8_lossy(&status.stderr);
            return Err(ProtocolError::UnsupportedResource(format!(
                "ffmpeg could not merge the streams: {}",
                stderr.lines().last().unwrap_or("unknown error").trim()
            )));
        }
        Ok(merged_path)
    }
}

fn parse_media_url(link: &str) -> Result<Url, ProtocolError> {
    Url::parse(link).map_err(|e| {
        ProtocolError::UnsupportedResource(format!("yt-dlp returned an invalid media URL: {e}"))
    })
}

async fn download_to(
    client: &Arc<HttpClient>,
    url: &Url,
    path: &std::path::Path,
) -> Result<(), ProtocolError> {
    let fetched = client.fetch(url, None).await?;
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|e| ProtocolError::UnsupportedResource(format!("cannot create temp file: {e}")))?;
    let mut stream = fetched.stream;
    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &bytes)
            .await
            .map_err(|e| ProtocolError::UnsupportedResource(format!("cannot write media stream: {e}")))?;
    }
    let _ = tokio::io::AsyncWriteExt::flush(&mut file).await;
    Ok(())
}

struct ResolvedMedia {
    url: Url,
    audio: Option<Url>,
    filename: String,
}

enum ReadState {
    Open(PathBuf),
    OpenFile(tokio::fs::File),
    Done,
}

fn file_stream(path: PathBuf) -> ByteStream {
    Box::pin(stream::unfold(ReadState::Open(path), |state| async move {
        let mut file = match state {
            ReadState::Open(path) => match tokio::fs::File::open(&path).await {
                Ok(file) => {
                    let _ = tokio::fs::remove_file(&path).await;
                    file
                }
                Err(e) => {
                    let error = NetError::Http(format!("cannot read the merged file: {e}"));
                    return Some((Err(error), ReadState::Done));
                }
            },
            ReadState::OpenFile(file) => file,
            ReadState::Done => return None,
        };
        let mut buffer = vec![0u8; 64 * 1024];
        match tokio::io::AsyncReadExt::read(&mut file, &mut buffer).await {
            Ok(0) => None,
            Ok(n) => {
                buffer.truncate(n);
                Some((Ok(bytes::Bytes::from(buffer)), ReadState::OpenFile(file)))
            }
            Err(e) => {
                let error = NetError::Http(format!("read error: {e}"));
                Some((Err(error), ReadState::Done))
            }
        }
    }))
}

#[async_trait]
impl ProtocolAdapter for MediaAdapter {
    fn name(&self) -> &'static str {
        "media"
    }

    fn supports(&self, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        let last = url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .unwrap_or("");
        !last.is_empty() && !last.contains('.')
    }

    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError> {
        let media = match self.extract(url).await {
            Ok(media) => media,
            // Not a media page (or extraction is unavailable): plain HTTP.
            Err(_) => return Ok(self.client.probe(url).await?),
        };
        if media.audio.is_some() {
            // Merged output has no size or range until FFmpeg has run.
            return Ok(ProbeInfo {
                final_url: media.url.to_string(),
                status: 200,
                total_size: None,
                range_supported: false,
                etag: None,
                last_modified: None,
                content_type: Some("video/x-matroska".to_string()),
                filename: Some(media.filename),
            });
        }
        let mut info = self.client.probe(&media.url).await?;
        info.filename = Some(media.filename);
        Ok(info)
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError> {
        let media = match self.extract(url).await {
            Ok(media) => media,
            Err(_) => return Ok(self.client.fetch(url, range).await?),
        };
        if let Some(audio) = media.audio {
            let merged = self.merge(&media.url, &audio).await?;
            return Ok(Fetched {
                status: 200,
                final_url: url.to_string(),
                total_size: None,
                stream: file_stream(merged),
            });
        }
        Ok(self.client.fetch(&media.url, range).await?)
    }
}
