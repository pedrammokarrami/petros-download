//! Local service and MCP server tests: real HTTP over loopback, real
//! WebSocket handshake, and the JSON-RPC contract an MCP client sees.

use std::time::Duration;

use serde_json::{json, Value};
use ude_sdk::DownloadEngine;
use ude_testkit::*;

const TOKEN: &str = "test-token-1234567890";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_service_requires_a_token_and_drives_the_engine() {
    let server = TestServer::start();
    let dir = temp_dir("service");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();
    let handle = ude_local_service::spawn(
        engine.clone(),
        tokio::runtime::Handle::current(),
        ude_local_service::ServiceConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            token: TOKEN.to_string(),
        },
    )
    .unwrap();
    let base = format!("http://{}", handle.addr);
    let client = reqwest::Client::new();

    let unauthorized = client
        .get(format!("{base}/downloads"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status().as_u16(), 401);

    let list: Value = client
        .get(format!("{base}/downloads"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["tasks"].as_array().unwrap().len(), 0);

    let created: Value = client
        .post(format!("{base}/downloads"))
        .bearer_auth(TOKEN)
        .json(&json!({ "url": server.data_url(64 * 1024, ""), "filename": "service.bin" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().expect("task id").to_string();

    let mut completed = false;
    for _ in 0..300 {
        let task: Value = client
            .get(format!("{base}/downloads/{id}"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if task["status"] == "completed" {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(completed, "service download never completed");
    assert_eq!(
        std::fs::read(dir.join("service.bin")).unwrap(),
        expected_bytes(64 * 1024)
    );

    // A directory outside the engine's download root is refused.
    let outside = client
        .post(format!("{base}/downloads"))
        .bearer_auth(TOKEN)
        .json(&json!({ "url": server.data_url(1024, ""), "filename": "x.bin", "directory": "/etc" }))
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status().as_u16(), 400);

    // WebSocket event stream: RFC 6455 handshake test vector.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut ws = tokio::net::TcpStream::connect(handle.addr).await.unwrap();
    let handshake = format!(
        "GET /events HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    ws.write_all(handshake.as_bytes()).await.unwrap();
    let mut buffer = [0u8; 512];
    let read = tokio::time::timeout(Duration::from_secs(10), ws.read(&mut buffer))
        .await
        .expect("ws handshake timed out")
        .unwrap();
    let response = String::from_utf8_lossy(&buffer[..read]).to_string();
    assert!(response.contains("101 Switching Protocols"), "{response}");
    assert!(response.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{response}");

    handle.shutdown();
    engine.shutdown().await.unwrap();
}

async fn mcp_call(engine: &DownloadEngine, id: u64, tool: &str, arguments: Value) -> Value {
    let request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
    .to_string();
    let response = ude_mcp::handle_line(engine, &request)
        .await
        .expect("tools/call must answer");
    serde_json::from_str(&response).expect("response is JSON")
}

fn payload_of(response: &Value) -> Value {
    assert_eq!(response["result"]["isError"], json!(false), "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    serde_json::from_str(text).expect("payload is JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_server_exposes_download_tools_and_uses_the_engine() {
    let server = TestServer::start();
    let dir = temp_dir("mcp");
    let engine = DownloadEngine::create_with(config(&dir)).await.unwrap();

    let init = ude_mcp::handle_line(
        &engine,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    )
    .await
    .unwrap();
    let init: Value = serde_json::from_str(&init).unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "ude-mcp");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    // Notifications take no reply.
    let note = ude_mcp::handle_line(
        &engine,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert!(note.is_none());

    let list = ude_mcp::handle_line(
        &engine,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    )
    .await
    .unwrap();
    let list: Value = serde_json::from_str(&list).unwrap();
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default().to_string())
        .collect();
    for expected in [
        "start_download",
        "list_downloads",
        "get_download",
        "pause_download",
        "resume_download",
        "cancel_download",
        "verify_download",
        "set_priority",
        "search_history",
    ] {
        assert!(names.iter().any(|n| n == expected), "missing tool {expected}");
    }

    let started = mcp_call(
        &engine,
        3,
        "start_download",
        json!({ "url": server.data_url(32 * 1024, ""), "filename": "mcp.bin" }),
    )
    .await;
    let id = payload_of(&started)["id"].as_str().unwrap().to_string();
    let finished = engine.wait(&id).await.unwrap();
    assert_eq!(finished.status.as_str(), "completed", "{:?}", finished.error);

    let fetched = mcp_call(&engine, 4, "get_download", json!({ "id": id })).await;
    assert_eq!(payload_of(&fetched)["status"], "completed");

    let history = mcp_call(&engine, 5, "search_history", json!({ "query": "mcp.bin" })).await;
    let found = payload_of(&history);
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["id"].as_str().unwrap(), id);

    let missing = mcp_call(&engine, 6, "pause_download", json!({ "id": "no-such-task" })).await;
    assert_eq!(missing["result"]["isError"], json!(true));
    assert!(missing["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("not found"));

    // The directory guard applies to MCP tools as well.
    let outside = mcp_call(
        &engine,
        7,
        "start_download",
        json!({ "url": server.data_url(1024, ""), "filename": "x.bin", "directory": "/etc" }),
    )
    .await;
    assert_eq!(outside["result"]["isError"], json!(true));

    // Unknown methods are JSON-RPC errors, not crashes.
    let unknown = ude_mcp::handle_line(
        &engine,
        r#"{"jsonrpc":"2.0","id":8,"method":"nope"}"#,
    )
    .await
    .unwrap();
    let unknown: Value = serde_json::from_str(&unknown).unwrap();
    assert_eq!(unknown["error"]["code"], json!(-32601));

    engine.shutdown().await.unwrap();
}
