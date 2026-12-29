//! Optional local service over the engine.
//!
//! Loopback only, bearer-token on every call, and every tool is a thin call
//! into the same SDK an embedded application uses. The service is never
//! required by the engine: it exists for browser extensions, MCP-style
//! clients and other processes that cannot link the library.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use ude_sdk::{is_within_directory, DownloadEngine, DownloadRequest, Event, Priority};

pub struct ServiceConfig {
    pub bind: SocketAddr,
    pub token: String,
}

pub struct ServiceHandle {
    pub addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl ServiceHandle {
    /// Stop accepting connections. In-flight requests finish on their threads.
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
    }
}

struct Shared {
    engine: DownloadEngine,
    handle: tokio::runtime::Handle,
    token: String,
    root: PathBuf,
}

/// Start the service on a background thread. Refuses non-loopback addresses
/// and tokens shorter than 16 characters.
pub fn spawn(
    engine: DownloadEngine,
    handle: tokio::runtime::Handle,
    config: ServiceConfig,
) -> std::io::Result<ServiceHandle> {
    if !config.bind.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the local service only binds to loopback addresses",
        ));
    }
    if config.token.len() < 16 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the local service token must be at least 16 characters",
        ));
    }
    let root = engine.engine().download_directory();
    let listener = TcpListener::bind(config.bind)?;
    let addr = listener.local_addr()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        engine,
        handle,
        token: config.token,
        root,
    });
    let flag = shutdown.clone();
    let join = thread::spawn(move || {
        for incoming in listener.incoming() {
            if flag.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(stream) = incoming {
                let shared = shared.clone();
                thread::spawn(move || {
                    let _ = serve_connection(stream, shared);
                });
            }
        }
    });
    Ok(ServiceHandle {
        addr,
        shutdown,
        join: Some(join),
    })
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> std::io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query_text) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let query: HashMap<String, String> = query_text
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            break;
        }
        let trimmed = header.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(1_048_576);
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(Some(Request {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn serve_connection(mut stream: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let Some(request) = read_request(&stream)? else {
        return Ok(());
    };
    let expected = format!("Bearer {}", shared.token);
    let header_ok = request
        .headers
        .get("authorization")
        .map(|value| value == &expected)
        .unwrap_or(false);
    // Browsers cannot set headers on a WebSocket handshake, so the event
    // stream also accepts the token as a query parameter.
    let query_ok = request.path == "/events"
        && request
            .query
            .get("token")
            .map(|value| value == &shared.token)
            .unwrap_or(false);
    if !header_ok && !query_ok {
        return write_json(
            &mut stream,
            401,
            &json!({ "error": "missing or invalid bearer token" }),
        );
    }
    if request.method == "GET" && request.path == "/events" {
        return ws_events(stream, &shared, &request.headers);
    }
    let (status, body) = route(&shared, &request);
    write_json(&mut stream, status, &body)
}

fn parse_priority(value: &str) -> Priority {
    match value {
        "low" => Priority::Low,
        "high" => Priority::High,
        _ => Priority::Normal,
    }
}

fn route(shared: &Shared, request: &Request) -> (u16, Value) {
    let path = request.path.trim_end_matches('/');
    let engine = &shared.engine;
    let method = request.method.as_str();
    match (method, path) {
        ("GET", "/health") => (
            200,
            json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }),
        ),
        ("GET", "/downloads") => {
            let tasks = shared.handle.block_on(engine.list_tasks());
            (200, json!({ "tasks": tasks }))
        }
        ("POST", "/downloads") => {
            #[derive(Deserialize)]
            struct NewDownload {
                url: String,
                filename: Option<String>,
                directory: Option<String>,
                connections: Option<u32>,
                priority: Option<String>,
                checksum: Option<String>,
            }
            let Ok(new) = serde_json::from_slice::<NewDownload>(&request.body) else {
                return (
                    400,
                    json!({ "error": "body must be JSON with at least a url" }),
                );
            };
            let mut wanted = DownloadRequest::new(new.url);
            if let Some(filename) = new.filename {
                wanted = wanted.with_filename(filename);
            }
            if let Some(directory) = new.directory {
                let candidate = PathBuf::from(&directory);
                if !is_within_directory(&shared.root, &candidate) {
                    return (
                        400,
                        json!({ "error": "directory must be inside the engine download directory" }),
                    );
                }
                wanted = wanted.with_directory(candidate);
            }
            if let Some(connections) = new.connections {
                wanted = wanted.with_connections(connections.clamp(1, 64));
            }
            if let Some(priority) = new.priority {
                wanted = wanted.with_priority(parse_priority(&priority));
            }
            if let Some(checksum) = new.checksum {
                wanted = wanted.with_checksum(checksum);
            }
            match shared.handle.block_on(engine.download(wanted)) {
                Ok(task) => (201, json!({ "id": task.id })),
                Err(e) => (400, json!({ "error": e.to_string() })),
            }
        }
        ("GET", p) if p.starts_with("/downloads/") => {
            let id = &p["/downloads/".len()..];
            match shared.handle.block_on(engine.get_task(id)) {
                Some(task) => (200, serde_json::to_value(task).unwrap_or(Value::Null)),
                None => (404, json!({ "error": "task not found" })),
            }
        }
        ("POST", p) if p.starts_with("/downloads/") => {
            let rest = &p["/downloads/".len()..];
            let Some((id, action)) = rest.rsplit_once('/') else {
                return (404, json!({ "error": "unknown route" }));
            };
            if action == "verify" {
                return match shared.handle.block_on(engine.verify_integrity(id)) {
                    Ok(report) => (200, serde_json::to_value(report).unwrap_or(Value::Null)),
                    Err(e) => (400, json!({ "error": e.to_string() })),
                };
            }
            if action == "priority" {
                #[derive(Deserialize)]
                struct PriorityBody {
                    priority: String,
                }
                let Ok(body) = serde_json::from_slice::<PriorityBody>(&request.body) else {
                    return (
                        400,
                        json!({ "error": "body must be {\"priority\": \"low|normal|high\"}" }),
                    );
                };
                return match shared
                    .handle
                    .block_on(engine.set_priority(id, parse_priority(&body.priority)))
                {
                    Ok(()) => (200, json!({ "id": id, "priority": body.priority })),
                    Err(e) => (400, json!({ "error": e.to_string() })),
                };
            }
            let outcome = match action {
                "pause" => shared.handle.block_on(engine.pause(id)),
                "resume" => shared.handle.block_on(engine.resume(id)),
                "cancel" => shared.handle.block_on(engine.cancel(id)),
                "retry" => shared.handle.block_on(engine.retry(id)),
                _ => return (404, json!({ "error": "unknown action" })),
            };
            match outcome {
                Ok(()) => (200, json!({ "ok": true })),
                Err(e) => (400, json!({ "error": e.to_string() })),
            }
        }
        ("DELETE", p) if p.starts_with("/downloads/") => {
            let id = &p["/downloads/".len()..];
            let delete_file = request
                .query
                .get("delete_file")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false);
            match shared.handle.block_on(engine.delete(id, delete_file)) {
                Ok(()) => (200, json!({ "deleted": id })),
                Err(e) => (400, json!({ "error": e.to_string() })),
            }
        }
        _ => (404, json!({ "error": "unknown route" })),
    }
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let text = body.to_string();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        text.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(text.as_bytes())?;
    stream.flush()
}

fn event_json(event: &Event) -> Value {
    match event {
        Event::Added(task) => json!({ "type": "added", "task": task }),
        Event::Updated(task) => json!({ "type": "updated", "task": task }),
        Event::Progress { id, progress } => {
            json!({ "type": "progress", "id": id, "progress": progress })
        }
        Event::Removed { id } => json!({ "type": "removed", "id": id }),
    }
}

fn ws_accept(key: &str) -> String {
    use base64::Engine as _;
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

fn write_ws_text(stream: &mut TcpStream, text: &str) -> std::io::Result<()> {
    let payload = text.as_bytes();
    let len = payload.len();
    let mut frame = Vec::with_capacity(len + 10);
    frame.push(0x81);
    if len < 126 {
        frame.push(len as u8);
    } else if len <= 0xFFFF {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame)?;
    stream.flush()
}

/// Server-sent engine events over a WebSocket (server-to-client text frames).
fn ws_events(
    mut stream: TcpStream,
    shared: &Shared,
    headers: &HashMap<String, String>,
) -> std::io::Result<()> {
    let key = headers
        .get("sec-websocket-key")
        .cloned()
        .unwrap_or_default();
    let accept = ws_accept(&key);
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(head.as_bytes())?;
    stream.flush()?;
    let mut events = shared.engine.subscribe();
    shared.handle.block_on(async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let text = event_json(&event).to_string();
                    if write_ws_text(&mut stream, &text).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    Ok(())
}
