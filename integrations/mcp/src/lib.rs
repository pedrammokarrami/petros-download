//! MCP server logic: JSON-RPC 2.0 over stdio, exposing the engine's download
//! operations as tools an AI agent can call.
//!
//! The server never grants filesystem access beyond the engine's download
//! directory: `start_download` refuses a `directory` outside it, and every
//! other tool works on task ids.

use serde_json::{json, Value};
use ude_sdk::{is_within_directory, DownloadEngine, DownloadRequest, Priority};

pub const PROTOCOL_VERSION: &str = "2024-11-05";

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required }
    })
}

fn id_schema() -> Value {
    json!({ "id": { "type": "string", "description": "Task id" } })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "start_download",
            "Queue a download. Returns the task id. The file is saved inside the engine download directory.",
            json!({
                "url": { "type": "string" },
                "filename": { "type": "string" },
                "directory": { "type": "string", "description": "Must be inside the engine download directory" },
                "connections": { "type": "integer" },
                "priority": { "type": "string", "enum": ["low", "normal", "high"] },
                "checksum": { "type": "string", "description": "sha256:<hex>, sha512:<hex> or blake3:<hex>" }
            }),
            &["url"],
        ),
        tool(
            "list_downloads",
            "List every download with its status, progress, speed and ETA.",
            json!({}),
            &[],
        ),
        tool("get_download", "Get one download by id.", id_schema(), &["id"]),
        tool(
            "pause_download",
            "Pause a download, keeping its bytes for a later resume.",
            id_schema(),
            &["id"],
        ),
        tool(
            "resume_download",
            "Resume a paused, failed or canceled download from where it stopped.",
            id_schema(),
            &["id"],
        ),
        tool("cancel_download", "Cancel a download.", id_schema(), &["id"]),
        tool(
            "retry_download",
            "Requeue a failed or canceled download.",
            id_schema(),
            &["id"],
        ),
        tool(
            "verify_download",
            "Re-hash a downloaded file against the checksum recorded on the task.",
            id_schema(),
            &["id"],
        ),
        tool(
            "set_priority",
            "Change a download's priority.",
            json!({
                "id": { "type": "string" },
                "priority": { "type": "string", "enum": ["low", "normal", "high"] }
            }),
            &["id", "priority"],
        ),
        tool(
            "search_history",
            "Search downloads by filename or URL text and/or status.",
            json!({
                "query": { "type": "string" },
                "status": { "type": "string", "enum": ["queued", "active", "paused", "completed", "failed", "canceled"] }
            }),
            &[],
        ),
    ]
}

fn priority_of(value: &str) -> Priority {
    match value {
        "low" => Priority::Low,
        "high" => Priority::High,
        _ => Priority::Normal,
    }
}

async fn call_tool(engine: &DownloadEngine, params: &Value) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing tool name".to_string())?;
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let text_arg = |key: &str| -> Option<String> {
        args.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
    };
    let id_arg = || -> Result<String, String> {
        text_arg("id").ok_or_else(|| "argument 'id' is required".to_string())
    };

    let payload: Value = match name {
        "start_download" => {
            let url =
                text_arg("url").ok_or_else(|| "argument 'url' is required".to_string())?;
            let mut request = DownloadRequest::new(url);
            if let Some(filename) = text_arg("filename") {
                request = request.with_filename(filename);
            }
            if let Some(directory) = text_arg("directory") {
                let root = engine.engine().download_directory();
                let candidate = std::path::PathBuf::from(&directory);
                if !is_within_directory(&root, &candidate) {
                    return Err("directory must be inside the engine download directory".to_string());
                }
                request = request.with_directory(candidate);
            }
            if let Some(connections) = args.get("connections").and_then(|v| v.as_u64()) {
                request = request.with_connections(connections.clamp(1, 64) as u32);
            }
            if let Some(priority) = text_arg("priority") {
                request = request.with_priority(priority_of(&priority));
            }
            if let Some(checksum) = text_arg("checksum") {
                request = request.with_checksum(checksum);
            }
            let task = engine.download(request).await.map_err(|e| e.to_string())?;
            json!({ "id": task.id })
        }
        "list_downloads" => serde_json::to_value(engine.list_tasks().await)
            .map_err(|e| e.to_string())?,
        "get_download" => {
            let id = id_arg()?;
            let task = engine
                .get_task(&id)
                .await
                .ok_or_else(|| format!("no download with id '{id}'"))?;
            serde_json::to_value(task).map_err(|e| e.to_string())?
        }
        "pause_download" => {
            let id = id_arg()?;
            engine.pause(&id).await.map_err(|e| e.to_string())?;
            json!({ "id": id, "paused": true })
        }
        "resume_download" => {
            let id = id_arg()?;
            engine.resume(&id).await.map_err(|e| e.to_string())?;
            json!({ "id": id, "resumed": true })
        }
        "cancel_download" => {
            let id = id_arg()?;
            engine.cancel(&id).await.map_err(|e| e.to_string())?;
            json!({ "id": id, "canceled": true })
        }
        "retry_download" => {
            let id = id_arg()?;
            engine.retry(&id).await.map_err(|e| e.to_string())?;
            json!({ "id": id, "requeued": true })
        }
        "verify_download" => {
            let id = id_arg()?;
            let report = engine.verify_integrity(&id).await.map_err(|e| e.to_string())?;
            serde_json::to_value(report).map_err(|e| e.to_string())?
        }
        "set_priority" => {
            let id = id_arg()?;
            let priority = text_arg("priority")
                .ok_or_else(|| "argument 'priority' is required".to_string())?;
            engine
                .set_priority(&id, priority_of(&priority))
                .await
                .map_err(|e| e.to_string())?;
            json!({ "id": id, "priority": priority })
        }
        "search_history" => {
            let query = text_arg("query").map(|q| q.to_lowercase());
            let status = text_arg("status");
            let tasks: Vec<_> = engine
                .list_tasks()
                .await
                .into_iter()
                .filter(|task| {
                    let status_ok = status
                        .as_ref()
                        .map(|s| task.status.as_str() == s.as_str())
                        .unwrap_or(true);
                    let query_ok = query
                        .as_ref()
                        .map(|q| {
                            task.filename.to_lowercase().contains(q.as_str())
                                || task.url.to_lowercase().contains(q.as_str())
                        })
                        .unwrap_or(true);
                    status_ok && query_ok
                })
                .collect();
            serde_json::to_value(tasks).map_err(|e| e.to_string())?
        }
        other => return Err(format!("unknown tool '{other}'")),
    };
    Ok(payload)
}

fn error_json(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        .to_string()
}

/// Handle one newline-delimited JSON-RPC message. Returns the response line,
/// or `None` for notifications that take no reply.
pub async fn handle_line(engine: &DownloadEngine, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let request: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(e) => return Some(error_json(Value::Null, -32700, &format!("invalid JSON: {e}"))),
    };
    let id = request.get("id").cloned();
    let method = request
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let outcome: Result<Value, (i64, String)> = match method.as_str() {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "ude-mcp", "version": env!("CARGO_PKG_VERSION") }
        })),
        "notifications/initialized" | "initialized" => return None,
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => match call_tool(engine, &params).await {
            Ok(payload) => Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string(&payload).unwrap_or_default() }],
                "isError": false
            })),
            Err(message) => Ok(json!({
                "content": [{ "type": "text", "text": message }],
                "isError": true
            })),
        },
        other => Err((-32601, format!("unknown method '{other}'"))),
    };
    let id = id?;
    Some(match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
        Err((code, message)) => error_json(id, code, &message),
    })
}
