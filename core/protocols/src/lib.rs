//! Protocol adapter layer.
//!
//! Every protocol is an adapter behind [`ProtocolAdapter`]: it can probe a
//! URL and fetch bytes with an optional inclusive byte range. The engine only
//! ever talks to this trait, so a new protocol (FTP, SFTP, BitTorrent, HLS)
//! is added as another adapter without touching the download machinery.
//!
//! An unsupported URL is never silently guessed at: the registry reports the
//! scheme and the exact reason it cannot be downloaded by this build.

use async_trait::async_trait;
use std::sync::Arc;
use thiserror::Error;
use url::Url;
use ude_net::{HttpClient, NetConfig, NetError};

pub use ude_net::{ByteStream, Fetched, ProbeInfo};

mod media;
mod streaming;
pub use media::{FFMPEG_ENV, MediaAdapter, YTDLP_ARGS_ENV, YTDLP_ENV};
pub use streaming::{DashAdapter, HlsAdapter};

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("protocol '{scheme}' cannot be downloaded by this build: {reason}")]
    Unsupported { scheme: String, reason: &'static str },
    #[error("cannot download this resource: {0}")]
    UnsupportedResource(String),
    #[error(transparent)]
    Net(#[from] NetError),
}

impl ProtocolError {
    /// True when retrying the same request may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, ProtocolError::Net(e) if e.is_transient())
    }
}

#[async_trait]
pub trait ProtocolAdapter: Send + Sync {
    /// Human-readable adapter name, used in logs and diagnostics.
    fn name(&self) -> &'static str;

    fn supports(&self, url: &Url) -> bool;

    /// Learn size, range support, validators and filename for `url`.
    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError>;

    /// Fetch the resource, or the inclusive byte range `start..=end`.
    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError>;
}

/// HTTP/HTTPS adapter: covers HTTP/1.1, HTTP/2 and, where the server offers
/// it, HTTP/3 through the underlying `reqwest`/`hyper` stack.
pub struct HttpAdapter {
    client: Arc<HttpClient>,
}

impl HttpAdapter {
    pub fn new(client: Arc<HttpClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ProtocolAdapter for HttpAdapter {
    fn name(&self) -> &'static str {
        "http"
    }

    fn supports(&self, url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https")
    }

    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError> {
        Ok(self.client.probe(url).await?)
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError> {
        Ok(self.client.fetch(url, range).await?)
    }
}

pub struct ProtocolRegistry {
    adapters: Vec<Arc<dyn ProtocolAdapter>>,
}

impl ProtocolRegistry {
    pub fn new(adapters: Vec<Arc<dyn ProtocolAdapter>>) -> Self {
        Self { adapters }
    }

    /// Registry with only the HTTP/HTTPS adapter (the minimal core build).
    pub fn http_only(cfg: NetConfig) -> Result<Self, NetError> {
        let client = Arc::new(HttpClient::new(cfg)?);
        Ok(Self::new(vec![Arc::new(HttpAdapter::new(client))]))
    }

    /// Registry with every adapter compiled into the workspace: HLS playlists,
    /// MPEG-DASH manifests, and the HTTP/HTTPS adapter for everything else.
    ///
    /// Order matters: the first adapter that accepts a URL wins, so the more
    /// specific HTTP-based adapters (which match on the manifest extension)
    /// are registered before the generic HTTP adapter.
    pub fn default_adapters(cfg: NetConfig) -> Result<Self, NetError> {
        let client = Arc::new(HttpClient::new(cfg)?);
        let mut adapters: Vec<Arc<dyn ProtocolAdapter>> = vec![
            Arc::new(HlsAdapter::new(client.clone())),
            Arc::new(DashAdapter::new(client.clone())),
        ];
        // Registered only when a yt-dlp binary actually runs, so builds
        // without it keep the plain HTTP path for every page URL.
        if let Some(media) = MediaAdapter::detect(client.clone()) {
            adapters.push(Arc::new(media));
        }
        adapters.push(Arc::new(HttpAdapter::new(client)));
        Ok(Self::new(adapters))
    }

    pub fn adapter_names(&self) -> Vec<&'static str> {
        self.adapters.iter().map(|a| a.name()).collect()
    }

    /// Pick the adapter for `url`, or explain precisely why none can serve it.
    pub fn adapter_for(&self, url: &Url) -> Result<Arc<dyn ProtocolAdapter>, ProtocolError> {
        if let Some(a) = self.adapters.iter().find(|a| a.supports(url)) {
            return Ok(a.clone());
        }
        let scheme = url.scheme().to_string();
        let reason = unsupported_reason(&scheme);
        Err(ProtocolError::Unsupported { scheme, reason })
    }
}

fn unsupported_reason(scheme: &str) -> &'static str {
    match scheme {
        "ftp" | "ftps" => "the FTP adapter is optional and not compiled into this build",
        "sftp" => "the SFTP adapter is optional (it needs an SSH implementation) and not compiled into this build",
        "dav" | "davs" | "webdav" => "the WebDAV adapter is optional and not compiled into this build",
        "magnet" => "the BitTorrent engine (magnet links) is optional and not compiled into this build",
        "rtsp" | "rtsps" => "the RTSP adapter is optional and not compiled into this build",
        _ => "no protocol adapter handles this URL scheme",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_only_registry_explains_missing_protocols() {
        let registry = ProtocolRegistry::http_only(NetConfig::local_first()).unwrap();
        let http = registry.adapter_for(&Url::parse("https://example.com/a.zip").unwrap());
        assert!(http.is_ok());
        assert_eq!(http.unwrap().name(), "http");

        let ftp = registry
            .adapter_for(&Url::parse("ftp://example.com/archive.zip").unwrap())
            .err()
            .expect("ftp should be rejected");
        let text = ftp.to_string();
        assert!(text.contains("ftp"), "{text}");
        assert!(text.contains("not compiled into this build"), "{text}");

        let magnet = registry
            .adapter_for(&Url::parse("magnet:?xt=urn:btih:0123456789abcdef").unwrap())
            .err()
            .expect("magnet should be rejected");
        assert!(magnet.to_string().contains("BitTorrent"));
    }
}
