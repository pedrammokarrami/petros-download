//! `ude-mcp` — an MCP server over stdio in front of the engine.
//!
//! Configure with MCP clients (Claude Desktop, agents, editors):
//!   command: ude-mcp
//!   env: UDE_DIR (download directory), UDE_DB (state database),
//!        UDE_ALLOW_PRIVATE=1 to allow loopback and private-network URLs.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use ude_sdk::{DownloadEngine, EngineConfig};

#[tokio::main]
async fn main() -> ExitCode {
    let dir = std::env::var("UDE_DIR").ok().map(PathBuf::from);
    let db = std::env::var("UDE_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("ude.sqlite"));
    let allow_private = std::env::var("UDE_ALLOW_PRIVATE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mut config = EngineConfig::default()
        .with_db(db)
        .allow_private_networks(allow_private);
    if let Some(dir) = dir {
        config = config.with_download_dir(dir);
    }
    let engine = match DownloadEngine::create_with(config).await {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("ude-mcp: could not start the engine: {e}");
            return ExitCode::from(2);
        }
    };

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if let Some(response) = ude_mcp::handle_line(&engine, &line).await {
            if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
                break;
            }
        }
    }
    let _ = engine.shutdown().await;
    ExitCode::SUCCESS
}
