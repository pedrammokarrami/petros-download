//! Rust SDK — the API an application embeds.
//!
//! ```no_run
//! use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, TaskStatus};
//!
//! # async fn demo() -> Result<(), ude_sdk::EngineError> {
//! let engine = DownloadEngine::create_with(
//!     EngineConfig::default()
//!         .with_download_dir("/tmp/downloads")
//!         .allow_private_networks(true),
//! )
//! .await?;
//! let task = engine
//!     .download(DownloadRequest::new("https://example.com/file.zip"))
//!     .await?;
//! let done = task.wait().await?;
//! assert_eq!(done.status, TaskStatus::Completed);
//! # Ok(())
//! # }
//! ```
//!
//! The standalone download manager, the CLI, the local service and any
//! embedding application all drive the engine through this surface. Nothing
//! here opens a window or assumes a UI.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::broadcast;
use ude_engine::Engine;
use ude_integrity::VerifyReport;

pub use ude_engine::{
    DownloadRequest, EngineConfig, EngineError, Event, FileVerificationReport, Priority, Progress,
    TaskSnapshot, TaskStatus,
};

/// A handle to one engine instance. Cloning is cheap and shares the engine.
#[derive(Clone)]
pub struct DownloadEngine {
    engine: Arc<Engine>,
}

impl DownloadEngine {
    /// Create an engine with the default configuration (in-memory state,
    /// current directory, secure URL policy).
    pub async fn create() -> Result<Self, EngineError> {
        Self::create_with(EngineConfig::default()).await
    }

    /// Create an engine from an explicit configuration.
    pub async fn create_with(config: EngineConfig) -> Result<Self, EngineError> {
        Ok(Self {
            engine: Arc::new(Engine::new(config).await?),
        })
    }

    /// Escape hatch to the full engine API.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Queue a download and return a handle to it.
    pub async fn download(&self, request: DownloadRequest) -> Result<DownloadTask, EngineError> {
        let snapshot = self.engine.download(request).await?;
        Ok(DownloadTask {
            engine: self.engine.clone(),
            id: snapshot.id,
        })
    }

    pub async fn get_task(&self, id: &str) -> Option<TaskSnapshot> {
        self.engine.get_task(id).await
    }

    pub async fn list_tasks(&self) -> Vec<TaskSnapshot> {
        self.engine.list_tasks().await
    }

    pub async fn pause(&self, id: &str) -> Result<(), EngineError> {
        self.engine.pause(id).await
    }

    pub async fn resume(&self, id: &str) -> Result<(), EngineError> {
        self.engine.resume(id).await
    }

    pub async fn cancel(&self, id: &str) -> Result<(), EngineError> {
        self.engine.cancel(id).await
    }

    pub async fn retry(&self, id: &str) -> Result<(), EngineError> {
        self.engine.retry(id).await
    }

    pub async fn delete(&self, id: &str, delete_file: bool) -> Result<(), EngineError> {
        self.engine.delete(id, delete_file).await
    }

    pub async fn set_priority(&self, id: &str, priority: Priority) -> Result<(), EngineError> {
        self.engine.set_priority(id, priority).await
    }

    pub fn set_download_directory(&self, dir: impl Into<PathBuf>) {
        self.engine.set_download_directory(dir);
    }

    pub fn set_bandwidth_limit(&self, limit_bps: Option<u64>) {
        self.engine.set_bandwidth_limit(limit_bps);
    }

    pub async fn verify_integrity(&self, id: &str) -> Result<VerifyReport, EngineError> {
        self.engine.verify_integrity(id).await
    }

    pub async fn get_progress(&self, id: &str) -> Option<Progress> {
        self.engine.get_progress(id).await
    }

    pub async fn get_speed(&self, id: &str) -> u64 {
        self.engine
            .get_progress(id)
            .await
            .map(|p| p.speed_bps)
            .unwrap_or(0)
    }

    pub async fn get_eta(&self, id: &str) -> Option<u64> {
        self.engine.get_progress(id).await.and_then(|p| p.eta_secs)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.engine.subscribe()
    }

    /// Wait until the task is no longer active (completed, failed, canceled or
    /// paused).
    pub async fn wait(&self, id: &str) -> Result<TaskSnapshot, EngineError> {
        self.engine.wait(id).await
    }

    pub async fn shutdown(&self) -> Result<(), EngineError> {
        self.engine.shutdown().await
    }
}

/// One download. Every method is idempotent and safe to call from any task.
#[derive(Clone)]
pub struct DownloadTask {
    engine: Arc<Engine>,
    pub id: String,
}

impl std::fmt::Debug for DownloadTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadTask").field("id", &self.id).finish()
    }
}

impl DownloadTask {
    pub async fn pause(&self) -> Result<(), EngineError> {
        self.engine.pause(&self.id).await
    }

    pub async fn resume(&self) -> Result<(), EngineError> {
        self.engine.resume(&self.id).await
    }

    pub async fn cancel(&self) -> Result<(), EngineError> {
        self.engine.cancel(&self.id).await
    }

    pub async fn retry(&self) -> Result<(), EngineError> {
        self.engine.retry(&self.id).await
    }

    pub async fn progress(&self) -> Option<Progress> {
        self.engine.get_progress(&self.id).await
    }

    pub async fn speed(&self) -> u64 {
        self.progress().await.map(|p| p.speed_bps).unwrap_or(0)
    }

    pub async fn eta(&self) -> Option<u64> {
        self.progress().await.and_then(|p| p.eta_secs)
    }

    pub async fn snapshot(&self) -> Option<TaskSnapshot> {
        self.engine.get_task(&self.id).await
    }

    /// Wait until the task is no longer active.
    pub async fn wait(&self) -> Result<TaskSnapshot, EngineError> {
        self.engine.wait(&self.id).await
    }

    pub async fn verify(&self) -> Result<VerifyReport, EngineError> {
        self.engine.verify_integrity(&self.id).await
    }

    pub async fn delete(&self, delete_file: bool) -> Result<(), EngineError> {
        self.engine.delete(&self.id, delete_file).await
    }
}

/// True when `candidate` is `root` or below it, folded lexically (`.` and
/// `..` resolved without touching the filesystem). Used by the local service
/// and the MCP server so a caller cannot pick an arbitrary directory.
pub fn is_within_directory(root: &std::path::Path, candidate: &std::path::Path) -> bool {
    fn normalize(path: &std::path::Path) -> std::path::PathBuf {
        let mut out = std::path::PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other.as_os_str()),
            }
        }
        out
    }
    normalize(candidate).starts_with(normalize(root))
}
