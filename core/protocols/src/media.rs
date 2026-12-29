//! Optional media extraction through an external `yt-dlp` process.
//!
//! When `yt-dlp` is installed (or `UDE_YTDLP` points at it) this adapter
//! handles page-like URLs: it asks yt-dlp for the available formats, picks the
//! best single-file format (highest resolution with both video and audio, or
//! the best audio-only one), and downloads the media URL it reports through
//! the same HTTP adapter — so byte ranges, resume and checksums all work.
//! Every failure (yt-dlp missing, extraction error, only split streams) falls
//! back to a plain HTTP download instead of failing the task.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use url::Url;
use ude_net::{Fetched, HttpClient};
use ude_security::sanitize_filename;

use crate::{ProbeInfo, ProtocolAdapter, ProtocolError};

/// Environment variable that overrides the yt-dlp executable.
pub const YTDLP_ENV: &str = "UDE_YTDLP";

pub struct MediaAdapter {
    client: Arc<HttpClient>,
    binary: PathBuf,
}

impl MediaAdapter {
    /// Returns an adapter only when the yt-dlp binary actually runs.
    pub fn detect(client: Arc<HttpClient>) -> Option<Self> {
        let binary = std::env::var_os(YTDLP_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("yt-dlp"));
        let works = Command::new(&binary)
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        works.then(|| Self { client, binary })
    }

    async fn extract(&self, url: &Url) -> Result<ResolvedMedia, ProtocolError> {
        let binary = self.binary.clone();
        let target = url.to_string();
        let output = tokio::task::spawn_blocking(move || {
            Command::new(binary)
                .args(["-J", "--no-playlist", "--no-warnings"])
                .arg(&target)
                .output()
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
        let title = info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("media");
        let ext = info
            .get("ext")
            .and_then(|v| v.as_str())
            .unwrap_or("mp4");
        let formats = info
            .get("formats")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut best: Option<(u64, String)> = None;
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
                if best.as_ref().map(|(h, _)| height > *h).unwrap_or(true) {
                    best = Some((height, link.to_string()));
                }
            } else if vcodec == "none" && acodec != "none" {
                if audio_only.as_ref().map(|(s, _)| size > *s).unwrap_or(true) {
                    audio_only = Some((size, link.to_string()));
                }
            }
        }
        let (link, extension) = match (best, audio_only) {
            (Some((_, link)), _) => (link, ext.to_string()),
            (None, Some((_, link))) => (link, "m4a".to_string()),
            (None, None) => {
                return Err(ProtocolError::UnsupportedResource(
                    "yt-dlp returned only separate video and audio streams; FFmpeg merging is not implemented yet".to_string(),
                ))
            }
        };
        let media_url = Url::parse(&link).map_err(|e| {
            ProtocolError::UnsupportedResource(format!("yt-dlp returned an invalid media URL: {e}"))
        })?;
        Ok(ResolvedMedia {
            url: media_url,
            filename: sanitize_filename(&format!("{title}.{extension}")),
        })
    }
}

struct ResolvedMedia {
    url: Url,
    filename: String,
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
        let mut info = self.client.probe(&media.url).await?;
        info.filename = Some(media.filename);
        Ok(info)
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError> {
        let target = match self.extract(url).await {
            Ok(media) => media.url,
            Err(_) => url.clone(),
        };
        Ok(self.client.fetch(&target, range).await?)
    }
}
