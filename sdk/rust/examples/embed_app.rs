//! A third-party application embedding the engine in-process: no window, no
//! external download manager, no daemon.
//!
//! Run with: `cargo run --example embed_app -- https://example.com/file.zip ./out`

use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, Event, TaskStatus};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(url) = args.next() else {
        eprintln!("usage: embed_app <url> [download-directory]");
        return Ok(());
    };
    let dir = args.next().unwrap_or_else(|| "./downloads".to_string());

    let engine = DownloadEngine::create_with(
        EngineConfig::default()
            .with_download_dir(dir)
            .allow_private_networks(true),
    )
    .await?;
    let mut events = engine.subscribe();

    let task = engine.download(DownloadRequest::new(url)).await?;
    println!("queued task {}", task.id);

    loop {
        tokio::select! {
            event = events.recv() => {
                if let Ok(Event::Progress { progress, .. }) = event {
                    println!(
                        "{:>5.1}%  {:.2} MB  {:.1} KB/s  connections {}",
                        progress.percentage,
                        progress.downloaded as f64 / 1_048_576.0,
                        progress.speed_bps as f64 / 1024.0,
                        progress.connections
                    );
                }
            }
            done = task.wait() => {
                let snapshot = done?;
                match snapshot.status {
                    TaskStatus::Completed => {
                        println!("completed: {}", snapshot.path.unwrap_or_default());
                    }
                    other => {
                        eprintln!("stopped: {} {}", other.as_str(), snapshot.error.unwrap_or_default());
                    }
                }
                break;
            }
        }
    }

    engine.shutdown().await?;
    Ok(())
}
