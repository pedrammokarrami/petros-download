//! Security primitives for untrusted input.
//!
//! Downloaded URLs are untrusted input: every URL, redirect destination,
//! filename and header-derived name passes through this crate before the
//! engine touches the network or the filesystem.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::{Host, Url};

#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("unsupported URL scheme '{0}' (expected http or https)")]
    UnsupportedScheme(String),
    #[error("URL has no host")]
    MissingHost,
    #[error("URL is too long ({0} bytes)")]
    UrlTooLong(usize),
    #[error("blocked host '{host}': {reason}")]
    BlockedHost { host: String, reason: &'static str },
    #[error("unsafe filename '{0}'")]
    UnsafeFilename(String),
}

/// Policy applied to URLs before they are fetched and on every redirect hop.
#[derive(Debug, Clone, Copy)]
pub struct UrlPolicy {
    /// Allow loopback, RFC1918, link-local and other non-public addresses.
    /// `false` is the secure default for server-side embedders (SSRF).
    pub allow_private_networks: bool,
    /// Allow plain `http://` in addition to `https://`.
    pub allow_http: bool,
    pub max_url_len: usize,
}

impl Default for UrlPolicy {
    fn default() -> Self {
        Self {
            allow_private_networks: false,
            allow_http: true,
            max_url_len: 8192,
        }
    }
}

impl UrlPolicy {
    /// Policy for a local-first desktop/mobile app that legitimately talks to
    /// LAN servers.
    pub fn local_first() -> Self {
        Self {
            allow_private_networks: true,
            ..Self::default()
        }
    }

    /// Parse and validate a URL against this policy.
    pub fn check_str(&self, raw: &str) -> Result<Url, SecurityError> {
        if raw.len() > self.max_url_len {
            return Err(SecurityError::UrlTooLong(raw.len()));
        }
        let url = Url::parse(raw).map_err(|e| SecurityError::InvalidUrl(e.to_string()))?;
        self.check_url(&url)?;
        Ok(url)
    }

    /// Validate an already parsed URL against this policy.
    pub fn check_url(&self, url: &Url) -> Result<(), SecurityError> {
        match url.scheme() {
            "https" => {}
            "http" if self.allow_http => {}
            other => return Err(SecurityError::UnsupportedScheme(other.to_string())),
        }
        let host = url.host().ok_or(SecurityError::MissingHost)?;
        match host {
            Host::Ipv4(v4) => self.check_ip(IpAddr::V4(v4), &v4.to_string()),
            Host::Ipv6(v6) => self.check_ip(IpAddr::V6(v6), &v6.to_string()),
            Host::Domain(domain) => {
                let d = domain.trim_end_matches('.').to_ascii_lowercase();
                if is_localhost_name(&d) {
                    return self.check_ip(
                        IpAddr::V4(Ipv4Addr::LOCALHOST),
                        &d,
                    );
                }
                Ok(())
            }
        }
    }

    fn check_ip(&self, ip: IpAddr, host: &str) -> Result<(), SecurityError> {
        if !self.allow_private_networks && ip_is_non_public(ip) {
            return Err(SecurityError::BlockedHost {
                host: host.to_string(),
                reason: "non-public address (loopback, private, link-local or reserved)",
            });
        }
        Ok(())
    }

    /// Validate a redirect hop.
    pub fn check_redirect(&self, from: &Url, to: &Url) -> Result<(), SecurityError> {
        if let Some(reason) = http_downgrade(from, to) {
            return Err(SecurityError::BlockedHost {
                host: to.host_str().unwrap_or_default().to_string(),
                reason,
            });
        }
        self.check_url(to)
    }
}

fn http_downgrade(from: &Url, to: &Url) -> Option<&'static str> {
    if from.scheme() == "https" && to.scheme() == "http" {
        Some("https to http downgrade on redirect")
    } else {
        None
    }
}

fn is_localhost_name(domain: &str) -> bool {
    domain == "localhost"
        || domain == "localhost.localdomain"
        || domain == "ip6-localhost"
        || domain.ends_with(".localhost")
}

/// True for addresses an attacker-controlled URL must not make a server reach
/// (loopback, private, CGNAT, link-local, multicast, documentation, reserved).
pub fn ip_is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => ipv4_is_non_public(v4),
        IpAddr::V6(v6) => ipv6_is_non_public(v6),
    }
}

fn ipv4_is_non_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let shared = o[0] == 100 && (o[1] & 0xc0) == 64; // 100.64.0.0/10
    let this_network = o[0] == 0; // 0.0.0.0/8
    let benchmark = o[0] == 198 && (o[1] & 0xfe) == 18; // 198.18.0.0/15
    let reserved_240 = o[0] >= 240;
    let ietf_192 = o[0] == 192 && o[1] == 0 && o[2] == 0;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || shared
        || this_network
        || benchmark
        || reserved_240
        || ietf_192
}

fn ipv6_is_non_public(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return ipv4_is_non_public(mapped);
    }
    let seg = ip.segments();
    let unique_local = (seg[0] & 0xfe00) == 0xfc00; // fc00::/7
    let link_local = (seg[0] & 0xffc0) == 0xfe80; // fe80::/10
    let documentation = seg[0] == 0x2001 && seg[1] == 0x0db8; // 2001:db8::/32
    let multicast = (seg[0] & 0xff00) == 0xff00; // ff00::/8
    ip == Ipv6Addr::LOCALHOST
        || ip == Ipv6Addr::UNSPECIFIED
        || multicast
        || unique_local
        || link_local
        || documentation
}

/// Decode RFC 3986 percent-escapes (no `+` to space translation).
pub fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Derive a safe filename from the last path segment of a URL.
pub fn filename_from_url(url: &Url) -> Option<String> {
    let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    let decoded = decode_percent(last);
    let name = sanitize_filename(&decoded);
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// Parse a `Content-Disposition` header for a filename (RFC 6266 / RFC 5987).
pub fn filename_from_content_disposition(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    // filename*=UTF-8''percent-encoded
    if let Some(pos) = lower.find("filename*=") {
        let rest = &value[pos + "filename*=".len()..];
        let raw = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
        let encoded = match raw.find("''") {
            Some(i) => &raw[i + 2..],
            None => raw,
        };
        let decoded = decode_percent(encoded);
        let name = sanitize_filename(&decoded);
        if !name.is_empty() {
            return Some(name);
        }
    }
    if let Some(pos) = lower.find("filename=") {
        let rest = &value[pos + "filename=".len()..];
        let raw = rest.split(';').next().unwrap_or("").trim();
        let unquoted = raw.trim_matches('"');
        let name = sanitize_filename(&decode_percent(unquoted));
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

const MAX_FILENAME_CHARS: usize = 180;

/// Reduce an arbitrary string to a single safe path component.
///
/// Removes directory separators, control characters, Windows-reserved
/// characters and device names, leading dots and trailing dots/spaces. Never
/// returns `.` or `..`; falls back to `download` when nothing is left.
pub fn sanitize_filename(input: &str) -> String {
    let last_segment = input
        .rsplit(['/', '\\'])
        .find(|s| !s.trim().is_empty())
        .unwrap_or("");
    let mut name: String = last_segment
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    name = name.trim().to_string();
    // Windows strips trailing dots and spaces; leading dots hide the file.
    name = name
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    name = name.trim_start_matches('.').to_string();
    name = collapse_whitespace(&name);
    if name.is_empty() || name == "." || name == ".." {
        return "download".to_string();
    }
    name = truncate_preserving_extension(&name, MAX_FILENAME_CHARS);
    if is_windows_device_name(&name) {
        name = format!("{name}.bin");
    }
    if name.is_empty() {
        "download".to_string()
    } else {
        name
    }
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn truncate_preserving_extension(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(pos) if pos > 0 && name.len() - pos <= 16 => (&name[..pos], &name[pos..]),
        _ => (name, ""),
    };
    let keep = max_chars.saturating_sub(ext.chars().count());
    let truncated: String = stem.chars().take(keep).collect();
    format!("{}{}", truncated.trim_end(), ext)
}

fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6"
            | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6"
            | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Join a sanitized filename to a directory, rejecting traversal.
pub fn safe_join(dir: &Path, filename: &str) -> Result<PathBuf, SecurityError> {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(SecurityError::UnsafeFilename(filename.to_string()));
    }
    let clean = sanitize_filename(filename);
    if clean == "." || clean == ".." || clean.is_empty() {
        return Err(SecurityError::UnsafeFilename(filename.to_string()));
    }
    Ok(dir.join(clean))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_targets_by_default() {
        let p = UrlPolicy::default();
        assert!(p.check_str("http://127.0.0.1:8080/x").is_err());
        assert!(p.check_str("http://localhost/x").is_err());
        assert!(p.check_str("http://192.168.1.5/x").is_err());
        assert!(p.check_str("http://[::1]/x").is_err());
        assert!(p.check_str("http://169.254.169.254/latest/meta-data").is_err());
        assert!(p.check_str("https://example.com/file.zip").is_ok());
    }

    #[test]
    fn allows_private_targets_when_asked() {
        let p = UrlPolicy::local_first();
        assert!(p.check_str("http://127.0.0.1:8080/x").is_ok());
        assert!(p.check_str("http://localhost/x").is_ok());
    }

    #[test]
    fn rejects_non_http_schemes() {
        let p = UrlPolicy::local_first();
        assert!(p.check_str("file:///etc/passwd").is_err());
        assert!(p.check_str("javascript:alert(1)").is_err());
        assert!(p.check_str("ftp://example.com/a").is_err());
    }

    #[test]
    fn sanitizes_hostile_filenames() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\windows\\system32"), "system32");
        assert_eq!(sanitize_filename("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_filename("CON"), "CON.bin");
        assert_eq!(sanitize_filename("...hidden..."), "hidden");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename("bad\u{0}name.txt"), "badname.txt");
        assert_eq!(sanitize_filename("what?"), "what_");
        assert_eq!(sanitize_filename("file.zip "), "file.zip");
        assert_eq!(sanitize_filename("..  "), "download");
    }

    #[test]
    fn truncates_long_names_keeping_extension() {
        let long = format!("{}.zip", "a".repeat(400));
        let short = sanitize_filename(&long);
        assert!(short.ends_with(".zip"));
        assert!(short.chars().count() <= MAX_FILENAME_CHARS);
    }

    #[test]
    fn safe_join_blocks_traversal() {
        let dir = Path::new("/tmp/downloads");
        assert_eq!(
            safe_join(dir, "file.zip").unwrap(),
            PathBuf::from("/tmp/downloads/file.zip")
        );
        assert!(safe_join(dir, "../evil").is_err());
        assert!(safe_join(dir, "sub/evil").is_err());
    }

    #[test]
    fn extracts_filename_from_url() {
        let url = Url::parse("https://example.com/a/b/My%20Report.pdf?x=1").unwrap();
        assert_eq!(filename_from_url(&url).unwrap(), "My Report.pdf");
        let url = Url::parse("https://example.com/").unwrap();
        assert!(filename_from_url(&url).is_none());
    }

    #[test]
    fn parses_content_disposition() {
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"report.pdf\""),
            Some("report.pdf".to_string())
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename*=UTF-8''caf%C3%A9.txt"),
            Some("café.txt".to_string())
        );
        assert_eq!(
            filename_from_content_disposition("inline; filename=plain.txt"),
            Some("plain.txt".to_string())
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"../../evil.sh\""),
            Some("evil.sh".to_string())
        );
    }

    #[test]
    fn blocks_downgrade_redirects() {
        let p = UrlPolicy::local_first();
        let from = Url::parse("https://example.com/a").unwrap();
        let to = Url::parse("http://example.com/a").unwrap();
        assert!(p.check_redirect(&from, &to).is_err());
    }
}
