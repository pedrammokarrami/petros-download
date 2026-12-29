//! Test harness: a small controllable HTTP/1.1 file server on loopback.
//!
//! The server is deliberately dumb and deterministic so tests can assert on
//! real wire behaviour: byte ranges, `Content-Length` presence, ETag values,
//! Basic auth, redirects, forced status codes, throttled bodies and abrupt
//! mid-body connection drops.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ude_engine::EngineConfig;

/// Expected Basic credentials the test server accepts: `user` / `pass`.
pub const BASIC_AUTH_HEADER: &str = "Basic dXNlcjpwYXNz";

pub struct TestServer {
    addr: SocketAddr,
    state: Arc<ServerState>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct ServerState {
    drops: AtomicUsize,
    requests: AtomicUsize,
    range_requests: AtomicUsize,
}

impl TestServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback test server");
        let addr = listener.local_addr().expect("test server address");
        let state = Arc::new(ServerState {
            drops: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            range_requests: AtomicUsize::new(0),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let state_for_thread = state.clone();
        let shutdown_for_thread = shutdown.clone();
        let join = thread::spawn(move || {
            for incoming in listener.incoming() {
                if shutdown_for_thread.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = incoming {
                    let state = state_for_thread.clone();
                    thread::spawn(move || {
                        let _ = handle_connection(stream, state);
                    });
                }
            }
        });
        Self {
            addr,
            state,
            shutdown,
            join: Some(join),
        }
    }

    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base(), path)
    }

    /// URL for `/file/<size>` with extra query parameters.
    pub fn data_url(&self, size: u64, params: &str) -> String {
        if params.is_empty() {
            self.url(&format!("/file/{size}"))
        } else {
            self.url(&format!("/file/{size}?{params}"))
        }
    }

    pub fn hls_url(&self, segs: u64, seg_size: u64) -> String {
        self.url(&format!("/hls/playlist.m3u8?segs={segs}&seg_size={seg_size}"))
    }

    pub fn hls_master_url(&self, segs: u64, seg_size: u64) -> String {
        self.url(&format!("/hls/master.m3u8?segs={segs}&seg_size={seg_size}"))
    }

    pub fn hls_live_url(&self, segs: u64, seg_size: u64) -> String {
        self.url(&format!(
            "/hls/playlist.m3u8?segs={segs}&seg_size={seg_size}&live=1"
        ))
    }

    pub fn dash_url(&self, segs: u64, seg_size: u64) -> String {
        self.url(&format!("/dash/manifest.mpd?segs={segs}&seg_size={seg_size}"))
    }

    pub fn requests(&self) -> usize {
        self.state.requests.load(Ordering::Relaxed)
    }

    /// Requests that carried a `Range` header and were answered with a range.
    pub fn range_requests(&self) -> usize {
        self.state.range_requests.load(Ordering::Relaxed)
    }

    /// How many further non-probe requests should be cut off mid-body.
    pub fn set_drop_budget(&self, budget: usize) {
        self.state.drops.store(budget, Ordering::Relaxed);
    }

    pub fn reset_counters(&self) {
        self.state.requests.store(0, Ordering::Relaxed);
        self.state.range_requests.store(0, Ordering::Relaxed);
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        // Wake the accept loop so it notices the shutdown flag.
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: Arc<ServerState>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    state.requests.fetch_add(1, Ordering::Relaxed);
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    respond(&mut stream, &state, &method, &target, &headers)
}

fn respond(
    stream: &mut TcpStream,
    state: &ServerState,
    method: &str,
    target: &str,
    headers: &HashMap<String, String>,
) -> std::io::Result<()> {
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let params: HashMap<&str, &str> = query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| kv.split_once('='))
        .collect();
    let number = |name: &str, default: usize| -> usize {
        query_get(&params, name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };

    if path == "/redirect" {
        let to = query_get(&params, "to").unwrap_or("/file/1024");
        let head = format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes())?;
        return Ok(());
    }

    let Some(size_text) = path.strip_prefix("/file/") else {
        if let Some(result) = serve_stream_routes(stream, &params, path) {
            return result;
        }
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    };
    let total: u64 = size_text.parse().unwrap_or(0);
    let pattern_offset = number("start", 0) as u64;

    if let Some(code_text) = query_get(&params, "status") {
        let code: u16 = code_text.parse().unwrap_or(500);
        let reason = match code {
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Error",
        };
        let auth = if code == 401 {
            "WWW-Authenticate: Basic realm=\"ude\"\r\n"
        } else {
            ""
        };
        let head = format!(
            "HTTP/1.1 {code} {reason}\r\n{auth}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes())?;
        return Ok(());
    }

    if query_get(&params, "auth") == Some("1") {
        let presented = headers.get("authorization").map(|v| v.as_str());
        if presented != Some(BASIC_AUTH_HEADER) {
            stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"ude\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Ok(());
        }
    }

    let ranges_enabled = query_get(&params, "ranges") != Some("0");
    let no_length = query_get(&params, "no_length") == Some("1");
    let chunk = number("chunk", 65_536).max(1);
    let delay_ms = number("delay_ms", 0);
    let drop_requested = query_get(&params, "drop") == Some("1");
    let range_header = headers.get("range").map(|v| v.as_str());
    let is_probe = range_header.map(|r| r.trim() == "bytes=0-0").unwrap_or(false);
    let requested_range = range_header.and_then(|r| parse_range(r, total));

    let (status_line, start, end, content_range) = if ranges_enabled {
        if let Some((s, e)) = requested_range {
            (
                "HTTP/1.1 206 Partial Content",
                s,
                e,
                Some(format!("bytes {s}-{e}/{total}")),
            )
        } else {
            (
                "HTTP/1.1 200 OK",
                0,
                total.saturating_sub(1),
                None,
            )
        }
    } else {
        ("HTTP/1.1 200 OK", 0, total.saturating_sub(1), None)
    };
    if ranges_enabled && requested_range.is_some() {
        state.range_requests.fetch_add(1, Ordering::Relaxed);
    }

    let length = if total == 0 || end < start {
        0
    } else {
        end - start + 1
    };
    let mut head = String::new();
    head.push_str(status_line);
    head.push_str("\r\n");
    if let Some(cr) = &content_range {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    if ranges_enabled {
        head.push_str("Accept-Ranges: bytes\r\n");
    }
    head.push_str(&format!("ETag: \"ude-{total}\"\r\n"));
    head.push_str("Content-Type: application/octet-stream\r\n");
    if let Some(name) = query_get(&params, "filename") {
        head.push_str(&format!(
            "Content-Disposition: attachment; filename=\"{name}\"\r\n"
        ));
    }
    if !no_length {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" || length == 0 {
        return Ok(());
    }

    // Simulated network interruption: send headers and a little of the body,
    // then close the socket.
    let mut to_send = length;
    if drop_requested && !is_probe {
        let mut budget = state.drops.load(Ordering::Relaxed);
        let mut consumed = false;
        while budget > 0 {
            match state.drops.compare_exchange_weak(
                budget,
                budget - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    consumed = true;
                    break;
                }
                Err(actual) => budget = actual,
            }
        }
        if consumed {
            to_send = to_send.min(4096);
        }
    }

    let mut position = start;
    let mut remaining = to_send;
    while remaining > 0 {
        let n = remaining.min(chunk as u64) as usize;
        let block = pattern_block(pattern_offset + position, n);
        if stream.write_all(&block).is_err() || stream.flush().is_err() {
            return Ok(());
        }
        position += n as u64;
        remaining -= n as u64;
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms as u64));
        }
    }
    Ok(())
}

fn send_bytes(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "{status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

/// HLS playlists and DASH manifests that point back at this server.
fn serve_stream_routes(
    stream: &mut TcpStream,
    params: &HashMap<&str, &str>,
    path: &str,
) -> Option<std::io::Result<()>> {
    let number = |name: &str, default: usize| -> usize {
        query_get(params, name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    match path {
        "/hls/playlist.m3u8" => {
            let segs = number("segs", 3).max(1);
            let seg_size = number("seg_size", 4096).max(1);
            let mut body = String::from(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:0\n",
            );
            for i in 0..segs {
                body.push_str("#EXTINF:1.0,\n");
                body.push_str(&format!("/file/{seg_size}?start={}\n", i * seg_size));
            }
            if number("live", 0) == 0 {
                body.push_str("#EXT-X-ENDLIST\n");
            }
            Some(send_bytes(
                stream,
                "HTTP/1.1 200 OK",
                "application/vnd.apple.mpegurl",
                body.as_bytes(),
            ))
        }
        "/hls/master.m3u8" => {
            let segs = number("segs", 3).max(1);
            let seg_size = number("seg_size", 4096).max(1);
            let body = format!(
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000,RESOLUTION=426x240\n/hls/playlist.m3u8?segs=2&seg_size=64\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1280x720\n/hls/playlist.m3u8?segs={segs}&seg_size={seg_size}\n"
            );
            Some(send_bytes(
                stream,
                "HTTP/1.1 200 OK",
                "application/vnd.apple.mpegurl",
                body.as_bytes(),
            ))
        }
        "/dash/manifest.mpd" => {
            let segs = number("segs", 3).max(1);
            let seg_size = number("seg_size", 4096).max(1);
            let body = format!(
                "<?xml version=\"1.0\"?>\n<MPD type=\"static\" mediaPresentationDuration=\"PT{segs}S\"><Period><AdaptationSet mimeType=\"video/mp4\"><Representation id=\"low\" bandwidth=\"1000\"><SegmentTemplate timescale=\"1\" duration=\"1\" startNumber=\"1\" media=\"/dash/seg$Number$.m4s?seg_size=64\"/></Representation><Representation id=\"v1\" bandwidth=\"800000\" mimeType=\"video/mp4\"><SegmentTemplate timescale=\"1\" duration=\"1\" startNumber=\"1\" initialization=\"/dash/init\" media=\"/dash/seg$Number$.m4s?seg_size={seg_size}\"/></Representation></AdaptationSet></Period></MPD>\n"
            );
            Some(send_bytes(
                stream,
                "HTTP/1.1 200 OK",
                "application/dash+xml",
                body.as_bytes(),
            ))
        }
        "/dash/init" => Some(send_bytes(
            stream,
            "HTTP/1.1 200 OK",
            "video/mp4",
            &DASH_INIT_BYTES,
        )),
        other => {
            let rest = other.strip_prefix("/dash/seg")?.strip_suffix(".m4s")?;
            let index: u64 = rest.parse().ok()?;
            let seg_size = number("seg_size", 4096).max(1) as u64;
            let offset = index.saturating_sub(1) * seg_size;
            Some(send_bytes(
                stream,
                "HTTP/1.1 200 OK",
                "video/mp4",
                &pattern_block(offset, seg_size as usize),
            ))
        }
    }
}

/// Deterministic DASH initialization segment used by the test harness.
pub const DASH_INIT_BYTES: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];

fn query_get<'a>(params: &HashMap<&'a str, &'a str>, name: &str) -> Option<&'a str> {
    params.get(name).copied()
}

fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = value.trim().strip_prefix("bytes=")?;
    let (start_text, end_text) = spec.split_once('-')?;
    let start: u64 = start_text.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_text.trim().is_empty() {
        total - 1
    } else {
        end_text.trim().parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

/// Deterministic test payload: byte `i` of every file served by the harness.
pub fn pattern_byte(i: u64) -> u8 {
    ((i.wrapping_mul(31) ^ (i >> 8) ^ (i >> 17)) & 0xff) as u8
}

pub fn pattern_block(offset: u64, len: usize) -> Vec<u8> {
    (0..len as u64).map(|k| pattern_byte(offset + k)).collect()
}

pub fn expected_bytes(size: u64) -> Vec<u8> {
    pattern_block(0, size as usize)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    ude_integrity::hash_bytes(bytes, ude_integrity::Algorithm::Sha256)
}

/// A unique, empty temporary directory removed at the end of the process.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ude-it-{name}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Engine config used by tests: loopback allowed, in-memory state.
pub fn config(dir: &Path) -> EngineConfig {
    EngineConfig::default()
        .with_download_dir(dir)
        .allow_private_networks(true)
}

pub fn flip_first_hex_digit(hex: &str) -> String {
    let mut out = String::with_capacity(hex.len());
    let first = hex.chars().next().unwrap_or('0');
    out.push(if first == '0' { '1' } else { '0' });
    out.push_str(&hex[first.len_utf8()..]);
    out
}
