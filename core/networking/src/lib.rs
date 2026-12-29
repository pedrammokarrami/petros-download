//! HTTP client used by the protocol adapters.
//!
//! Built on `reqwest` (hyper + rustls). One client is shared by the whole
//! engine so connections are pooled and kept alive across segments and tasks.
//! Redirects are validated hop by hop against the security policy; every
//! request asks for `Accept-Encoding: identity` so byte offsets stay true.

use bytes::Bytes;
use futures_util::Stream;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::time::Duration;
use url::Url;
use ude_security::{SecurityError, UrlPolicy};

pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, NetError>> + Send>>;


#[derive(Debug)]
pub enum NetError {
    Security(SecurityError),
    Http(String),
    Status { status: u16, url: String },
    Timeout,
    ClientBuild(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Security(e) => write!(f, "security error: {e}"),
            NetError::Http(message) => write!(f, "HTTP error: {message}"),
            NetError::Status { status, url } => write!(
                f,
                "server answered {status} for {url}: {}",
                NetError::explain_status(*status)
            ),
            NetError::Timeout => write!(f, "request timed out"),
            NetError::ClientBuild(message) => {
                write!(f, "could not build HTTP client: {message}")
            }
        }
    }
}

impl std::error::Error for NetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            NetError::Security(e) => Some(e),
            _ => None,
        }
    }
}

impl From<SecurityError> for NetError {
    fn from(e: SecurityError) -> Self {
        NetError::Security(e)
    }
}

impl NetError {
    /// True for errors worth retrying (connection resets, timeouts, 5xx/429).
    pub fn is_transient(&self) -> bool {
        match self {
            NetError::Http(_) | NetError::Timeout => true,
            NetError::Status { status, .. } => {
                *status == 408 || *status == 429 || (500..600).contains(status)
            }
            _ => false,
        }
    }

    /// User-facing explanation of an HTTP failure status.
    pub fn explain_status(status: u16) -> &'static str {
        match status {
            401 => "authentication required (HTTP 401): add credentials for this server",
            403 => "access denied (HTTP 403): the server refused this resource",
            404 => "not found (HTTP 404): the server has no file at this URL",
            410 => "gone (HTTP 410): the resource was removed from the server",
            416 => "range not satisfiable (HTTP 416): the server rejected the byte range",
            429 => "rate limited (HTTP 429): the server asked us to slow down",
            500..=599 => "server error (HTTP 5xx): the server failed to answer",
            _ => "unexpected HTTP status",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetConfig {
    pub connect_timeout: Duration,
    pub probe_timeout: Duration,
    pub max_retries: u32,
    pub user_agent: String,
    pub proxy: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub url_policy: UrlPolicy,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            probe_timeout: Duration::from_secs(30),
            max_retries: 4,
            user_agent: format!("UniversalDownloadEngine/{}", env!("CARGO_PKG_VERSION")),
            proxy: None,
            username: None,
            password: None,
            headers: Vec::new(),
            url_policy: UrlPolicy::default(),
        }
    }
}

impl NetConfig {
    /// Configuration whose URL policy allows loopback and private networks,
    /// for local-first applications and tests.
    pub fn local_first() -> Self {
        Self {
            url_policy: UrlPolicy::local_first(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub final_url: String,
    pub status: u16,
    pub total_size: Option<u64>,
    pub range_supported: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub filename: Option<String>,
}

pub struct Fetched {
    pub status: u16,
    pub final_url: String,
    /// Total size when the response states it (200 Content-Length, or
    /// Content-Range total on 206).
    pub total_size: Option<u64>,
    pub stream: ByteStream,
}

#[derive(Clone)]
pub struct HttpClient {
    client: Client,
    cfg: NetConfig,
}

impl HttpClient {
    pub fn new(cfg: NetConfig) -> Result<Self, NetError> {
        let policy = cfg.url_policy;
        let redirect = Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            let next = attempt.url();
            let verdict = match attempt.previous().last() {
                Some(from) => policy.check_redirect(from, next),
                None => policy.check_url(next),
            };
            match verdict {
                Ok(()) => attempt.follow(),
                Err(e) => attempt.error(e),
            }
        });
        let mut builder = Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .redirect(redirect)
            .user_agent(cfg.user_agent.clone())
            .pool_idle_timeout(Duration::from_secs(90));
        if let Some(proxy) = &cfg.proxy {
            let p = reqwest::Proxy::all(proxy).map_err(|e| NetError::ClientBuild(e.to_string()))?;
            builder = builder.proxy(p);
        }
        let client = builder
            .build()
            .map_err(|e| NetError::ClientBuild(e.to_string()))?;
        Ok(Self { client, cfg })
    }

    pub fn config(&self) -> &NetConfig {
        &self.cfg
    }

    fn request(&self, url: &Url) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .get(url.as_str())
            .header(ACCEPT_ENCODING, "identity");
        if let (Some(user), Some(pass)) = (&self.cfg.username, &self.cfg.password) {
            req = req.basic_auth(user, Some(pass));
        }
        for (name, value) in &self.cfg.headers {
            req = req.header(name.as_str(), value.as_str());
        }
        req
    }

    /// Inspect a resource before downloading: size, byte-range support,
    /// validators (ETag / Last-Modified) and the server's filename.
    pub async fn probe(&self, url: &Url) -> Result<ProbeInfo, NetError> {
        self.cfg.url_policy.check_url(url)?;
        let req = self
            .request(url)
            .header(RANGE, "bytes=0-0")
            .timeout(self.cfg.probe_timeout);
        let resp = req.send().await.map_err(map_reqwest)?;
        let status = resp.status();
        let final_url = resp.url().to_string();
        let headers = resp.headers().clone();
        let etag = header_string(&headers, ETAG);
        let last_modified = header_string(&headers, LAST_MODIFIED);
        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let filename = headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(ude_security::filename_from_content_disposition);

        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            // A zero-byte file answers 416 to a 0-0 probe.
            return Ok(ProbeInfo {
                final_url,
                status: status.as_u16(),
                total_size: Some(0),
                range_supported: true,
                etag,
                last_modified,
                content_type,
                filename,
            });
        }
        if !status.is_success() {
            return Err(NetError::Status {
                status: status.as_u16(),
                url: final_url,
            });
        }

        let content_range = headers
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let (range_supported, total_size) = if status == StatusCode::PARTIAL_CONTENT {
            let total = content_range.as_deref().and_then(parse_content_range_total);
            (true, total)
        } else {
            // 200: the server ignored the Range header and sent the whole body.
            let total = headers
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            (false, total)
        };
        // Dropping the response body releases the probe connection.
        drop(resp);
        Ok(ProbeInfo {
            final_url,
            status: status.as_u16(),
            total_size,
            range_supported,
            etag,
            last_modified,
            content_type,
            filename,
        })
    }

    /// Fetch a small text resource (HLS playlists, DASH manifests).
    pub async fn fetch_text(&self, url: &Url) -> Result<String, NetError> {
        self.cfg.url_policy.check_url(url)?;
        let req = self.request(url).timeout(self.cfg.probe_timeout);
        let resp = req.send().await.map_err(map_reqwest)?;
        let status = resp.status();
        let final_url = resp.url().to_string();
        if !status.is_success() {
            return Err(NetError::Status {
                status: status.as_u16(),
                url: final_url,
            });
        }
        resp.text().await.map_err(map_reqwest)
    }

    /// Fetch the whole resource or an inclusive byte range.
    pub async fn fetch(&self, url: &Url, range: Option<(u64, u64)>) -> Result<Fetched, NetError> {
        self.cfg.url_policy.check_url(url)?;
        let mut req = self.request(url);
        if let Some((start, end)) = range {
            req = req.header(RANGE, format!("bytes={start}-{end}"));
        }
        let resp = req.send().await.map_err(map_reqwest)?;
        let status = resp.status();
        let final_url = resp.url().to_string();
        if !(status == StatusCode::OK || status == StatusCode::PARTIAL_CONTENT) {
            return Err(NetError::Status {
                status: status.as_u16(),
                url: final_url,
            });
        }
        let total_size = if status == StatusCode::PARTIAL_CONTENT {
            resp.headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total)
        } else {
            resp.content_length()
        };
        let stream = resp.bytes_stream();
        let mapped = futures_util::StreamExt::map(stream, |item| match item {
            Ok(bytes) => Ok(bytes),
            Err(e) => Err(map_reqwest(e)),
        });
        Ok(Fetched {
            status: status.as_u16(),
            final_url,
            total_size,
            stream: Box::pin(mapped),
        })
    }
}

fn header_string(headers: &reqwest::header::HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

/// Parse `bytes 0-0/1234` (or `bytes 0-0/*`) for the total length.
pub fn parse_content_range_total(value: &str) -> Option<u64> {
    let (_, total) = value.rsplit_once('/')?;
    let trimmed = total.trim();
    if trimmed == "*" {
        None
    } else {
        trimmed.parse::<u64>().ok()
    }
}

fn map_reqwest(e: reqwest::Error) -> NetError {
    if e.is_timeout() {
        NetError::Timeout
    } else {
        NetError::Http(e.to_string())
    }
}

/// Exponential backoff delay for retry attempt `attempt` (0-based):
/// 250 ms, 500 ms, 1 s, 2 s ... capped at 8 s.
pub fn backoff_delay(attempt: u32) -> Duration {
    Duration::from_millis((250u64 << attempt.min(5)).min(8000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_range() {
        assert_eq!(parse_content_range_total("bytes 0-0/1234"), Some(1234));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_total("garbage"), None);
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff_delay(0), Duration::from_millis(250));
        assert_eq!(backoff_delay(1), Duration::from_millis(500));
        assert_eq!(backoff_delay(10), Duration::from_millis(8000));
    }

    #[test]
    fn explains_statuses() {
        assert!(NetError::explain_status(401).contains("authentication"));
        assert!(NetError::explain_status(404).contains("not found"));
        assert!(NetError::Status { status: 503, url: "x".into() }.is_transient());
        assert!(!NetError::Status { status: 404, url: "x".into() }.is_transient());
    }
}
