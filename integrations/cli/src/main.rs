//! `ude` — command line interface to the Universal Download Engine.
//!
//! The CLI is a thin shell over the same SDK every other embedding uses:
//! it owns no download logic of its own.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ude_integrity::{verify_file, Checksum};
use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, Priority, TaskSnapshot, TaskStatus};

const HELP: &str = "\
ude — Universal Download Engine CLI

USAGE:
    ude download <url> [options]
    ude list [--db <path>]
    ude verify <file> --sha256 <hex> | --checksum <algorithm>:<hex>
    ude --help

DOWNLOAD OPTIONS:
    --dir <path>          Directory to save into (default: current directory)
    --name <filename>     Filename to save as (default: from the URL)
    --connections <n>     Parallel connections, 1..=8 (default: automatic)
    --checksum <c>        Verify before finalizing: sha256:<hex>, sha512:<hex>, blake3:<hex>
    --sha256 <hex>        Shorthand for --checksum sha256:<hex>
    --limit <bytes/s>     Global bandwidth limit
    --priority <p>        low | normal | high
    --db <path>           State database (default: ude.sqlite, enables resume)
    --quiet               Only print the final result

EXIT CODES:
    0 success · 2 download or verification failed · 64 usage error
";

struct Parsed {
    positional: Vec<String>,
    flags: Vec<(String, String)>,
}

impl Parsed {
    fn parse(args: &[String]) -> Self {
        let mut positional = Vec::new();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if let Some(rest) = arg.strip_prefix("--") {
                if let Some((name, value)) = rest.split_once('=') {
                    flags.push((name.to_string(), value.to_string()));
                } else if rest == "quiet" || rest == "help" {
                    flags.push((rest.to_string(), "true".to_string()));
                } else {
                    let value = args.get(i + 1).cloned().unwrap_or_default();
                    if args.get(i + 1).is_some() {
                        i += 1;
                    }
                    flags.push((rest.to_string(), value));
                }
            } else {
                positional.push(arg.clone());
            }
            i += 1;
        }
        Self { positional, flags }
    }

    fn flag(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let command = args[0].clone();
    let parsed = Parsed::parse(&args[1..]);
    match command.as_str() {
        "download" => cmd_download(parsed).await,
        "list" => cmd_list(parsed).await,
        "verify" => cmd_verify(parsed),
        other => {
            eprintln!("unknown command '{other}'\n\n{HELP}");
            ExitCode::from(64)
        }
    }
}

fn db_path(parsed: &Parsed) -> PathBuf {
    parsed
        .flag("db")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ude.sqlite"))
}

fn checksum_from_flags(parsed: &Parsed) -> Result<Option<String>, String> {
    if let Some(value) = parsed.flag("checksum") {
        let parsed_checksum = Checksum::parse(value).map_err(|e| e.to_string())?;
        return Ok(Some(format!(
            "{}:{}",
            parsed_checksum.algorithm.as_str(),
            parsed_checksum.hex
        )));
    }
    if let Some(hex) = parsed.flag("sha256") {
        let parsed_checksum = Checksum::parse(&format!("sha256:{hex}")).map_err(|e| e.to_string())?;
        return Ok(Some(format!("sha256:{}", parsed_checksum.hex)));
    }
    Ok(None)
}

async fn cmd_download(parsed: Parsed) -> ExitCode {
    let Some(url) = parsed.positional.first().cloned() else {
        eprintln!("download needs a URL\n\n{HELP}");
        return ExitCode::from(64);
    };
    let checksum = match checksum_from_flags(&parsed) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid checksum: {e}");
            return ExitCode::from(64);
        }
    };
    let mut config = EngineConfig::default()
        .with_db(db_path(&parsed))
        .allow_private_networks(true);
    if let Some(dir) = parsed.flag("dir") {
        config = config.with_download_dir(dir);
    }
    if let Some(limit) = parsed.flag("limit") {
        match limit.parse::<u64>() {
            Ok(v) => config.bandwidth_limit_bps = Some(v),
            Err(_) => {
                eprintln!("--limit expects bytes per second");
                return ExitCode::from(64);
            }
        }
    }

    let engine = match DownloadEngine::create_with(config).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("could not start engine: {e}");
            return ExitCode::from(2);
        }
    };

    let mut request = DownloadRequest::new(url);
    if let Some(name) = parsed.flag("name") {
        request = request.with_filename(name);
    }
    if let Some(dir) = parsed.flag("dir") {
        request = request.with_directory(dir);
    }
    if let Some(conns) = parsed.flag("connections") {
        match conns.parse::<u32>() {
            Ok(n) => request = request.with_connections(n),
            Err(_) => {
                eprintln!("--connections expects a number");
                return ExitCode::from(64);
            }
        }
    }
    if let Some(priority) = parsed.flag("priority") {
        request = request.with_priority(match priority {
            "low" => Priority::Low,
            "high" => Priority::High,
            _ => Priority::Normal,
        });
    }
    if let Some(checksum) = checksum {
        request = request.with_checksum(checksum);
    }

    let task = match engine.download(request).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot queue download: {e}");
            return ExitCode::from(2);
        }
    };
    let quiet = parsed.has("quiet");
    if !quiet {
        println!("task {}", task.id);
    }

    let mut last_print: Option<Instant> = None;
    let snapshot = loop {
        let Some(snapshot) = task.snapshot().await else {
            eprintln!("task disappeared");
            return ExitCode::from(2);
        };
        let due = last_print
            .map(|t| t.elapsed() >= Duration::from_millis(250))
            .unwrap_or(true);
        if !quiet && due {
            print!("\r{}", render_progress(&snapshot));
            use std::io::Write;
            let _ = std::io::stdout().flush();
            last_print = Some(Instant::now());
        }
        if matches!(
            snapshot.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Canceled | TaskStatus::Paused
        ) {
            break snapshot;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if !quiet {
        println!("\r{}", render_progress(&snapshot));
    }

    let code = match snapshot.status {
        TaskStatus::Completed => {
            println!(
                "saved {} ({} bytes)",
                snapshot.path.clone().unwrap_or_default(),
                snapshot.downloaded
            );
            ExitCode::SUCCESS
        }
        other => {
            eprintln!(
                "download {}: {}",
                other.as_str(),
                snapshot.error.clone().unwrap_or_default()
            );
            ExitCode::from(2)
        }
    };
    let _ = engine.shutdown().await;
    code
}

fn render_progress(snapshot: &TaskSnapshot) -> String {
    let total = match snapshot.total_size {
        Some(t) => format!("{:.2} MB", t as f64 / 1_048_576.0),
        None => "unknown size".to_string(),
    };
    let eta = match snapshot.eta_secs {
        Some(e) if snapshot.status == TaskStatus::Active => format!("{e}s"),
        _ => "-".to_string(),
    };
    format!(
        "{:<9} {:>5.1}%  {:>8.2} MB / {:<12} {:>8.1} KB/s  eta {:>6}  conns {}",
        snapshot.status.as_str(),
        snapshot.percentage(),
        snapshot.downloaded as f64 / 1_048_576.0,
        total,
        snapshot.speed_bps as f64 / 1024.0,
        eta,
        snapshot.connections
    )
}

async fn cmd_list(parsed: Parsed) -> ExitCode {
    let config = EngineConfig::default()
        .with_db(db_path(&parsed))
        .allow_private_networks(true);
    let engine = match DownloadEngine::create_with(config).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("could not open database: {e}");
            return ExitCode::from(2);
        }
    };
    let tasks = engine.list_tasks().await;
    if tasks.is_empty() {
        println!("no downloads");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<20} {:<9} {:>7} {:>10}  {}",
        "id", "status", "done%", "size", "filename"
    );
    for t in tasks {
        let size = t
            .total_size
            .map(|s| format!("{:.2} MB", s as f64 / 1_048_576.0))
            .unwrap_or_else(|| "?".to_string());
        println!(
            "{:<20} {:<9} {:>6.1}% {:>10}  {}",
            t.id,
            t.status.as_str(),
            t.percentage(),
            size,
            t.filename
        );
    }
    let _ = engine.shutdown().await;
    ExitCode::SUCCESS
}

fn cmd_verify(parsed: Parsed) -> ExitCode {
    let Some(file) = parsed.positional.first() else {
        eprintln!("verify needs a file\n\n{HELP}");
        return ExitCode::from(64);
    };
    let checksum = match checksum_from_flags(&parsed) {
        Ok(Some(c)) => c,
        Ok(None) => {
            eprintln!("verify needs --sha256 <hex> or --checksum <algorithm>:<hex>");
            return ExitCode::from(64);
        }
        Err(e) => {
            eprintln!("invalid checksum: {e}");
            return ExitCode::from(64);
        }
    };
    let checksum = match Checksum::parse(&checksum) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid checksum: {e}");
            return ExitCode::from(64);
        }
    };
    match verify_file(std::path::Path::new(file), &checksum) {
        Ok(report) => {
            if report.matches {
                println!(
                    "ok  {}  {}  ({} bytes)",
                    report.algorithm.as_str(),
                    report.actual,
                    report.bytes_hashed
                );
                ExitCode::SUCCESS
            } else {
                eprintln!("MISMATCH\n  expected {}\n  actual   {}", report.expected, report.actual);
                ExitCode::from(2)
            }
        }
        Err(e) => {
            eprintln!("cannot verify: {e}");
            ExitCode::from(2)
        }
    }
}
