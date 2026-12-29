//! `ude-service` — runs the loopback-only local service in front of the engine.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ude_local_service::{spawn, ServiceConfig};
use ude_sdk::{DownloadEngine, EngineConfig};

const HELP: &str = "\
ude-service — optional loopback-only service over the Universal Download Engine

USAGE:
    ude-service [options]

OPTIONS:
    --port <port>      Port on 127.0.0.1 (default: 8737)
    --dir <path>       Download directory (default: current directory)
    --db <path>        State database (default: ude.sqlite)
    --token <token>    Bearer token, at least 16 characters (default: $UDE_SERVICE_TOKEN,
                       or a generated one printed at startup)
    --allow-private    Allow loopback and private-network URLs
";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let mut port: u16 = 8737;
    let mut dir: Option<PathBuf> = None;
    let mut db = PathBuf::from("ude.sqlite");
    let mut token = std::env::var("UDE_SERVICE_TOKEN").ok();
    let mut allow_private = false;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = args.get(i + 1).cloned();
        match flag {
            "--allow-private" => allow_private = true,
            "--port" => port = value.and_then(|v| v.parse().ok()).unwrap_or(port),
            "--dir" => dir = value.map(PathBuf::from),
            "--db" => db = value.map(PathBuf::from).unwrap_or(db),
            "--token" => token = value,
            _ => {}
        }
        i += if flag.starts_with("--") && flag != "--allow-private" { 2 } else { 1 };
    }
    let token = token.filter(|t| t.len() >= 16).unwrap_or_else(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{nanos:032x}")
    });

    let mut config = EngineConfig::default()
        .with_db(db)
        .allow_private_networks(allow_private);
    if let Some(dir) = dir {
        config = config.with_download_dir(dir);
    }
    let engine = match DownloadEngine::create_with(config).await {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("could not start the engine: {e}");
            return ExitCode::from(2);
        }
    };
    let bind = format!("127.0.0.1:{port}").parse().expect("loopback address");
    let handle = match spawn(
        engine.clone(),
        tokio::runtime::Handle::current(),
        ServiceConfig { bind, token: token.clone() },
    ) {
        Ok(handle) => handle,
        Err(e) => {
            eprintln!("could not start the service: {e}");
            return ExitCode::from(2);
        }
    };
    println!("ude-service listening on http://{}", handle.addr);
    println!("bearer token: {token}");
    let mut ticker = tokio::time::interval(Duration::from_secs(3600));
    loop {
        ticker.tick().await;
    }
}
