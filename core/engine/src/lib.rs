//! Universal Download Engine — embeddable core.
//!
//! The engine is independent from any user interface. An application creates
//! one [`Engine`], queues [`DownloadRequest`]s, and follows progress through
//! [`Engine::subscribe`] or by polling [`Engine::get_task`].
//!
//! What this build does today, all of it tested:
//!
//! * HTTP/HTTPS downloads with byte-range probing (size, ETag, Last-Modified)
//! * dynamic segmentation with work stealing across pooled connections
//! * direct-to-file writing at fixed offsets, preallocated, `.part` staging
//! * pause / resume / cancel / retry / delete, persisted in SQLite
//! * restart recovery: segments and byte counters survive a process restart
//! * single-connection fallback when the server ignores ranges
//! * SHA-256 / SHA-512 / BLAKE3 verification before a download is finalized
//! * a priority scheduler with a concurrency cap and a global bandwidth limit
//! * SSRF / path-traversal / hostile-filename protection with secure defaults

pub mod segmentation;
mod runner;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{broadcast, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use ude_integrity::{Checksum, IntegrityError, VerifyReport};
use ude_net::{NetConfig, NetError};
use ude_protocols::{ProtocolError, ProtocolRegistry};
use ude_security::{filename_from_url, safe_join, sanitize_filename, SecurityError};
use ude_storage::{StorageError, Store, TaskRecord};

pub use ude_integrity::VerifyReport as FileVerificationReport;

use crate::segmentation::SegmentPool;

pub(crate) const UNKNOWN_TOTAL: u64 = u64::MAX;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("task not found: {0}")]
    NotFound(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error(transparent)]
    Security(#[from] SecurityError),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error(transparent)]
    Net(#[from] NetError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Integrity(#[from] IntegrityError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("network error: {0}")]
    Network(String),
    #[error("integrity check failed: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },
    #[error("internal error: {0}")]
    Internal(String),
}

// ---------------------------------------------------------------------------
// Public value types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Active,
    Paused,
    Completed,
    Failed,
    Canceled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Active => "active",
            TaskStatus::Paused => "paused",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Canceled => "canceled",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "queued" => TaskStatus::Queued,
            "active" => TaskStatus::Active,
            "completed" => TaskStatus::Completed,
            "failed" => TaskStatus::Failed,
            "canceled" => TaskStatus::Canceled,
            _ => TaskStatus::Paused,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Canceled
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    Normal,
    High,
}

impl Priority {
    pub fn as_i64(&self) -> i64 {
        match self {
            Priority::Low => -1,
            Priority::Normal => 0,
            Priority::High => 1,
        }
    }

    pub fn from_i64(v: i64) -> Self {
        match v {
            v if v < 0 => Priority::Low,
            v if v > 0 => Priority::High,
            _ => Priority::Normal,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub percentage: f64,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub connections: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub id: String,
    pub url: String,
    pub final_url: Option<String>,
    pub filename: String,
    pub directory: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub downloaded: u64,
    pub total_size: Option<u64>,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub connections: u32,
    pub checksum: Option<String>,
    pub error: Option<String>,
    /// Final path of the completed file (the `.part` file while in flight).
    pub path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
}

impl TaskSnapshot {
    pub fn percentage(&self) -> f64 {
        percentage(self.downloaded, self.total_size)
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Added(TaskSnapshot),
    Updated(TaskSnapshot),
    Progress { id: String, progress: Progress },
    Removed { id: String },
}

fn percentage(downloaded: u64, total: Option<u64>) -> f64 {
    match total {
        Some(t) if t > 0 => ((downloaded as f64 / t as f64) * 100.0).min(100.0),
        Some(_) => 100.0,
        None => 0.0,
    }
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{:x}", nanos, n)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Configuration and requests
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Default directory for new downloads. No platform path is hardcoded:
    /// the default is the process's current directory, embedders set their own.
    pub download_dir: PathBuf,
    /// SQLite file. `None` keeps state in memory (useful for tests/embedding).
    pub db_path: Option<PathBuf>,
    /// Conservative default connection count.
    pub default_connections: u32,
    /// Safe maximum; larger values are clamped.
    pub max_connections: u32,
    /// Segments are never planned smaller than this.
    pub min_segment_size: u64,
    /// How many tasks may download at the same time.
    pub max_concurrent_tasks: usize,
    /// Global bandwidth limit in bytes per second (`None` = unlimited).
    pub bandwidth_limit_bps: Option<u64>,
    /// Re-queue tasks that were active when the previous process stopped.
    pub auto_resume: bool,
    pub net: NetConfig,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            download_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            db_path: None,
            default_connections: 4,
            max_connections: 8,
            min_segment_size: 1024 * 1024,
            max_concurrent_tasks: 3,
            bandwidth_limit_bps: None,
            auto_resume: false,
            net: NetConfig::default(),
        }
    }
}

impl EngineConfig {
    pub fn with_download_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.download_dir = dir.into();
        self
    }

    pub fn with_db(mut self, path: impl Into<PathBuf>) -> Self {
        self.db_path = Some(path.into());
        self
    }

    /// Permit loopback and private-network URLs (local-first apps).
    pub fn allow_private_networks(mut self, allow: bool) -> Self {
        self.net.url_policy.allow_private_networks = allow;
        self
    }
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub filename: Option<String>,
    pub directory: Option<PathBuf>,
    pub connections: Option<u32>,
    pub priority: Priority,
    pub checksum: Option<String>,
}

impl DownloadRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            filename: None,
            directory: None,
            connections: None,
            priority: Priority::Normal,
            checksum: None,
        }
    }

    pub fn with_filename(mut self, name: impl Into<String>) -> Self {
        self.filename = Some(name.into());
        self
    }

    pub fn with_directory(mut self, dir: impl Into<PathBuf>) -> Self {
        self.directory = Some(dir.into());
        self
    }

    pub fn with_connections(mut self, connections: u32) -> Self {
        self.connections = Some(connections);
        self
    }

    pub fn with_priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_checksum(mut self, checksum: impl Into<String>) -> Self {
        self.checksum = Some(checksum.into());
        self
    }
}

fn canonical_checksum(raw: &str) -> Result<String, EngineError> {
    let parsed = Checksum::parse(raw)?;
    Ok(format!("{}:{}", parsed.algorithm.as_str(), parsed.hex))
}

// ---------------------------------------------------------------------------
// Runtime state
// ---------------------------------------------------------------------------

pub(crate) struct ProgressState {
    downloaded: AtomicU64,
    total: AtomicU64,
    connections: AtomicU32,
}

impl Default for ProgressState {
    fn default() -> Self {
        Self {
            downloaded: AtomicU64::new(0),
            // `UNKNOWN_TOTAL` (not 0) means "server did not tell us the size".
            total: AtomicU64::new(UNKNOWN_TOTAL),
            connections: AtomicU32::new(0),
        }
    }
}

impl ProgressState {
    pub(crate) fn downloaded(&self) -> u64 {
        self.downloaded.load(Ordering::Relaxed)
    }

    pub(crate) fn set_downloaded(&self, v: u64) {
        self.downloaded.store(v, Ordering::Relaxed);
    }

    pub(crate) fn add_downloaded(&self, n: u64) {
        self.downloaded.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn total(&self) -> Option<u64> {
        match self.total.load(Ordering::Relaxed) {
            UNKNOWN_TOTAL => None,
            v => Some(v),
        }
    }

    pub(crate) fn set_total(&self, total: Option<u64>) {
        self.total
            .store(total.unwrap_or(UNKNOWN_TOTAL), Ordering::Relaxed);
    }

    pub(crate) fn connections(&self) -> u32 {
        self.connections.load(Ordering::Relaxed)
    }

    pub(crate) fn set_connections(&self, n: u32) {
        self.connections.store(n, Ordering::Relaxed);
    }
}

struct SlotState {
    status: TaskStatus,
    token: Option<CancellationToken>,
}

struct SpeedState {
    initialized: bool,
    speed_bps: u64,
}

pub(crate) struct TaskSlot {
    pub(crate) id: String,
    pub(crate) created_at: i64,
    pub(crate) progress: Arc<ProgressState>,
    priority: AtomicI64,
    state: Mutex<SlotState>,
    speed: Mutex<SpeedState>,
}

impl TaskSlot {
    fn new(id: &str, created_at: i64, priority: Priority, status: TaskStatus) -> Self {
        Self {
            id: id.to_string(),
            created_at,
            progress: Arc::new(ProgressState::default()),
            priority: AtomicI64::new(priority.as_i64()),
            state: Mutex::new(SlotState {
                status,
                token: None,
            }),
            speed: Mutex::new(SpeedState {
                initialized: false,
                speed_bps: 0,
            }),
        }
    }

    pub(crate) fn status(&self) -> TaskStatus {
        lock(&self.state).status
    }

    pub(crate) fn set_status(&self, status: TaskStatus) {
        lock(&self.state).status = status;
    }

    fn priority(&self) -> Priority {
        Priority::from_i64(self.priority.load(Ordering::Relaxed))
    }

    fn set_priority(&self, priority: Priority) {
        self.priority.store(priority.as_i64(), Ordering::Relaxed);
    }

    /// Atomically move Queued -> Active and remember the run's token.
    fn try_start(&self, token: CancellationToken) -> bool {
        let mut st = lock(&self.state);
        if st.status == TaskStatus::Queued {
            st.status = TaskStatus::Active;
            st.token = Some(token);
            true
        } else {
            false
        }
    }

    /// Move a Queued/Active task to `new_status`, returning its run token so
    /// the caller can cancel the in-flight transfer.
    fn stop(&self, new_status: TaskStatus) -> (bool, Option<CancellationToken>) {
        let mut st = lock(&self.state);
        if matches!(st.status, TaskStatus::Queued | TaskStatus::Active) {
            st.status = new_status;
            (true, st.token.take())
        } else {
            (false, None)
        }
    }

    /// Smooth a fresh speed sample into a displayed rate plus ETA.
    pub(crate) fn sample(
        &self,
        instant_bps: u64,
        downloaded: u64,
        total: Option<u64>,
        connections: u32,
    ) -> Progress {
        let speed_bps = {
            let mut sp = lock(&self.speed);
            sp.speed_bps = if sp.initialized {
                (sp.speed_bps as f64 * 0.7 + instant_bps as f64 * 0.3) as u64
            } else {
                sp.initialized = true;
                instant_bps
            };
            sp.speed_bps
        };
        let eta_secs = match (total, speed_bps) {
            (Some(t), s) if s > 0 && t > downloaded => Some((t - downloaded) / s),
            _ => None,
        };
        Progress {
            downloaded,
            total,
            percentage: percentage(downloaded, total),
            speed_bps,
            eta_secs,
            connections,
        }
    }
}

/// Global bandwidth limiter (leaky bucket over a reserved timeline).
pub(crate) struct RateLimiter {
    rate_bps: AtomicU64,
    next_free: Mutex<Instant>,
}

impl RateLimiter {
    pub(crate) fn new(limit: Option<u64>) -> Self {
        Self {
            rate_bps: AtomicU64::new(limit.unwrap_or(0)),
            next_free: Mutex::new(Instant::now()),
        }
    }

    pub(crate) fn set_rate(&self, limit: Option<u64>) {
        self.rate_bps.store(limit.unwrap_or(0), Ordering::Relaxed);
    }

    /// Account for `bytes` before they are written; sleeps until this chunk's
    /// slot on the timeline arrives.
    pub(crate) async fn consume(&self, bytes: u64, token: &CancellationToken) {
        let rate = self.rate_bps.load(Ordering::Relaxed);
        if rate == 0 || bytes == 0 {
            return;
        }
        let wait_until = {
            let mut next = lock(&self.next_free);
            let now = Instant::now();
            let start = if *next > now { *next } else { now };
            let slot = Duration::from_secs_f64(bytes as f64 / rate as f64);
            // Sleep until this chunk's slot has fully elapsed, so the average
            // rate over a transfer matches the configured limit.
            *next = start + slot;
            *next
        };
        let now = Instant::now();
        if wait_until > now {
            tokio::select! {
                _ = token.cancelled() => {}
                _ = tokio::time::sleep(wait_until - now) => {}
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunOutcome {
    Completed,
    Paused,
    Canceled,
}

struct Settings {
    download_dir: PathBuf,
    bandwidth_limit_bps: Option<u64>,
}

pub(crate) struct Inner {
    pub(crate) cfg: EngineConfig,
    settings: RwLock<Settings>,
    pub(crate) store: Arc<Store>,
    pub(crate) registry: ProtocolRegistry,
    tasks: Mutex<HashMap<String, Arc<TaskSlot>>>,
    pub(crate) events: broadcast::Sender<Event>,
    schedule_notify: Notify,
    pub(crate) limiter: Arc<RateLimiter>,
    shutdown: CancellationToken,
}

impl Inner {
    pub(crate) fn slot(&self, id: &str) -> Option<Arc<TaskSlot>> {
        lock(&self.tasks).get(id).cloned()
    }

    fn download_dir(&self) -> PathBuf {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .download_dir
            .clone()
    }

    fn bandwidth_limit(&self) -> Option<u64> {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .bandwidth_limit_bps
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Persist the byte counter (and segment table when ranged) during a run.
    pub(crate) fn persist_progress(
        &self,
        task_id: &str,
        downloaded: u64,
        pool: Option<&SegmentPool>,
    ) {
        if let Some(pool) = pool {
            let _ = self.store.save_segments(task_id, &pool.records());
        }
        if let Ok(Some(mut rec)) = self.store.load_task(task_id) {
            if rec.downloaded != downloaded {
                rec.downloaded = downloaded;
                rec.updated_at = now_secs();
                let _ = self.store.upsert_task(&rec);
            }
        }
    }

    fn snapshot_of(&self, rec: &TaskRecord) -> TaskSnapshot {
        let slot = self.slot(&rec.id);
        let status = slot
            .as_ref()
            .map(|s| s.status())
            .unwrap_or_else(|| TaskStatus::parse(&rec.status));
        let (live_downloaded, live_total, connections) = match &slot {
            Some(s) => (
                s.progress.downloaded(),
                s.progress.total(),
                s.progress.connections(),
            ),
            None => (0, None, 1),
        };
        let total_size = rec.total_size.or(live_total);
        let downloaded = match status {
            TaskStatus::Completed => total_size.unwrap_or(rec.downloaded.max(live_downloaded)),
            _ => rec.downloaded.max(live_downloaded),
        };
        let (speed_bps, eta_secs) = match &slot {
            Some(s) if status == TaskStatus::Active => {
                let sp = lock(&s.speed);
                let eta = match (total_size, sp.speed_bps) {
                    (Some(t), speed) if speed > 0 && t > downloaded => {
                        Some((t - downloaded) / speed)
                    }
                    _ => None,
                };
                (sp.speed_bps, eta)
            }
            _ => (0, None),
        };
        let priority = slot
            .as_ref()
            .map(|s| s.priority())
            .unwrap_or_else(|| Priority::from_i64(rec.priority));
        let path = safe_join(Path::new(&rec.directory), &rec.filename)
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        TaskSnapshot {
            id: rec.id.clone(),
            url: rec.url.clone(),
            final_url: rec.final_url.clone(),
            filename: rec.filename.clone(),
            directory: rec.directory.clone(),
            status,
            priority,
            downloaded,
            total_size,
            speed_bps,
            eta_secs,
            connections,
            checksum: rec.checksum.clone(),
            error: rec.error.clone(),
            path,
            created_at: rec.created_at,
            updated_at: rec.updated_at,
            completed_at: rec.completed_at,
        }
    }

    /// Called once when a run stops, however it stopped.
    pub(crate) fn finish_run(&self, id: &str, outcome: Result<RunOutcome, EngineError>) {
        let (slot, mut rec) = match (self.slot(id), self.store.load_task(id).ok().flatten()) {
            (Some(slot), Some(rec)) => (slot, rec),
            _ => {
                self.schedule_notify.notify_waiters();
                return;
            }
        };
        let now = now_secs();
        let live = slot.progress.downloaded().max(rec.downloaded);
        let mut error: Option<String> = None;
        match outcome {
            Ok(RunOutcome::Completed) => {
                slot.set_status(TaskStatus::Completed);
                rec.status = TaskStatus::Completed.as_str().to_string();
                rec.error = None;
                rec.total_size = rec.total_size.or(slot.progress.total());
                rec.downloaded = rec.total_size.unwrap_or(live);
                rec.completed_at = Some(now);
            }
            Ok(RunOutcome::Paused) => {
                if slot.status() == TaskStatus::Active {
                    slot.set_status(TaskStatus::Paused);
                }
                rec.status = slot.status().as_str().to_string();
                rec.downloaded = live;
            }
            Ok(RunOutcome::Canceled) => {
                slot.set_status(TaskStatus::Canceled);
                rec.status = TaskStatus::Canceled.as_str().to_string();
                rec.downloaded = live;
            }
            Err(e) => {
                let message = e.to_string();
                slot.set_status(TaskStatus::Failed);
                rec.status = TaskStatus::Failed.as_str().to_string();
                rec.downloaded = live;
                rec.error = Some(message.clone());
                error = Some(message);
            }
        }
        rec.updated_at = now;
        let _ = self.store.upsert_task(&rec);
        let snapshot = self.snapshot_of(&rec);
        self.emit(Event::Updated(snapshot));
        if error.is_some() {
            // The error text already travels in the snapshot; nothing else to do.
        }
        self.schedule_notify.notify_waiters();
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

pub struct Engine {
    inner: Arc<Inner>,
    scheduler: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.inner.shutdown.cancel();
        if let Some(handle) = lock(&self.scheduler).take() {
            handle.abort();
        }
    }
}

impl Engine {
    pub async fn new(cfg: EngineConfig) -> Result<Self, EngineError> {
        let store = match &cfg.db_path {
            Some(path) => Store::open(path)?,
            None => Store::open_in_memory()?,
        };
        let max_concurrent = cfg.max_concurrent_tasks.max(1);
        let registry = ProtocolRegistry::default_adapters(cfg.net.clone())?;
        let limiter = Arc::new(RateLimiter::new(cfg.bandwidth_limit_bps));
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            settings: RwLock::new(Settings {
                download_dir: cfg.download_dir.clone(),
                bandwidth_limit_bps: cfg.bandwidth_limit_bps,
            }),
            store: Arc::new(store),
            registry,
            tasks: Mutex::new(HashMap::new()),
            events,
            schedule_notify: Notify::new(),
            limiter,
            shutdown: CancellationToken::new(),
            cfg,
        });

        for rec in inner.store.list_tasks()? {
            let mut status = TaskStatus::parse(&rec.status);
            if matches!(status, TaskStatus::Active | TaskStatus::Queued) {
                // No run can outlive the process that owned it.
                status = if inner.cfg.auto_resume {
                    TaskStatus::Queued
                } else {
                    TaskStatus::Paused
                };
            }
            let slot = Arc::new(TaskSlot::new(
                &rec.id,
                rec.created_at,
                Priority::from_i64(rec.priority),
                status,
            ));
            slot.progress.set_total(rec.total_size);
            slot.progress.set_downloaded(rec.downloaded);
            lock(&inner.tasks).insert(rec.id.clone(), slot);
        }

        let semaphore = Arc::new(Semaphore::new(max_concurrent));
        let scheduler_inner = inner.clone();
        let scheduler = tokio::spawn(async move { scheduler_loop(scheduler_inner, semaphore).await });
        inner.schedule_notify.notify_waiters();
        Ok(Self {
            inner,
            scheduler: Mutex::new(Some(scheduler)),
        })
    }

    fn slot(&self, id: &str) -> Result<Arc<TaskSlot>, EngineError> {
        self.inner
            .slot(id)
            .ok_or_else(|| EngineError::NotFound(id.to_string()))
    }

    fn emit_updated(&self, id: &str) {
        if let Ok(Some(rec)) = self.inner.store.load_task(id) {
            self.inner.emit(Event::Updated(self.inner.snapshot_of(&rec)));
        }
    }

    fn set_record_status(
        &self,
        id: &str,
        status: TaskStatus,
        error: Option<String>,
    ) -> Result<(), EngineError> {
        if let Some(mut rec) = self.inner.store.load_task(id)? {
            rec.status = status.as_str().to_string();
            rec.error = error;
            rec.updated_at = now_secs();
            self.inner.store.upsert_task(&rec)?;
        }
        Ok(())
    }

    /// Queue a download. Identical targets already known to the engine
    /// (same URL, directory and filename, not failed or canceled) are
    /// returned instead of downloaded twice.
    pub async fn download(&self, req: DownloadRequest) -> Result<TaskSnapshot, EngineError> {
        let url = self
            .inner
            .cfg
            .net
            .url_policy
            .check_str(req.url.trim())
            .map_err(|e| EngineError::InvalidRequest(e.to_string()))?;
        let directory = req
            .directory
            .clone()
            .unwrap_or_else(|| self.inner.download_dir());
        let filename = match &req.filename {
            Some(name) => sanitize_filename(name),
            None => filename_from_url(&url).unwrap_or_else(|| "download".to_string()),
        };
        let checksum = match &req.checksum {
            Some(raw) if !raw.trim().is_empty() => Some(canonical_checksum(raw)?),
            _ => None,
        };
        let directory_str = directory.to_string_lossy().into_owned();

        for rec in self.inner.store.list_tasks()? {
            if rec.url == url.as_str()
                && rec.directory == directory_str
                && rec.filename == filename
                && !matches!(
                    TaskStatus::parse(&rec.status),
                    TaskStatus::Failed | TaskStatus::Canceled
                )
            {
                return Ok(self.inner.snapshot_of(&rec));
            }
        }

        let id = new_id();
        let now = now_secs();
        let connections = req
            .connections
            .map(|c| c.clamp(1, self.inner.cfg.max_connections.max(1)));
        let rec = TaskRecord {
            id: id.clone(),
            url: url.to_string(),
            final_url: None,
            filename,
            directory: directory_str,
            total_size: None,
            downloaded: 0,
            status: TaskStatus::Queued.as_str().to_string(),
            etag: None,
            last_modified: None,
            range_supported: None,
            priority: req.priority.as_i64(),
            connections,
            checksum,
            error: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        self.inner.store.upsert_task(&rec)?;
        let slot = Arc::new(TaskSlot::new(&id, now, req.priority, TaskStatus::Queued));
        lock(&self.inner.tasks).insert(id.clone(), slot);
        let snapshot = self.inner.snapshot_of(&rec);
        self.inner.emit(Event::Added(snapshot.clone()));
        self.inner.schedule_notify.notify_waiters();
        Ok(snapshot)
    }

    /// Stop an active or queued download, keeping its bytes for a later resume.
    pub async fn pause(&self, id: &str) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        let (changed, token) = slot.stop(TaskStatus::Paused);
        if let Some(t) = token {
            t.cancel();
        }
        if changed {
            self.set_record_status(id, TaskStatus::Paused, None)?;
            self.emit_updated(id);
        }
        Ok(())
    }

    /// Queue a paused, failed or canceled download again from where it stopped.
    pub async fn resume(&self, id: &str) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        if matches!(slot.status(), TaskStatus::Active | TaskStatus::Completed) {
            return Ok(());
        }
        slot.set_status(TaskStatus::Queued);
        self.set_record_status(id, TaskStatus::Queued, None)?;
        self.emit_updated(id);
        self.inner.schedule_notify.notify_waiters();
        Ok(())
    }

    /// Stop a download for good. Partial bytes stay on disk unless the task
    /// is deleted.
    pub async fn cancel(&self, id: &str) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        let (changed, token) = slot.stop(TaskStatus::Canceled);
        if let Some(t) = token {
            t.cancel();
        }
        if changed {
            self.set_record_status(id, TaskStatus::Canceled, None)?;
            self.emit_updated(id);
        }
        Ok(())
    }

    /// Requeue a failed or canceled download.
    pub async fn retry(&self, id: &str) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        if matches!(slot.status(), TaskStatus::Failed | TaskStatus::Canceled) {
            slot.set_status(TaskStatus::Queued);
            self.set_record_status(id, TaskStatus::Queued, None)?;
            self.emit_updated(id);
            self.inner.schedule_notify.notify_waiters();
        }
        Ok(())
    }

    /// Remove a task from the engine and its database. With `delete_files`
    /// the completed file and any `.part` file are removed from disk.
    pub async fn delete(&self, id: &str, delete_files: bool) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        let (_, token) = slot.stop(TaskStatus::Canceled);
        if let Some(t) = token {
            t.cancel();
        }
        let rec = self.inner.store.load_task(id)?;
        lock(&self.inner.tasks).remove(id);
        self.inner.store.delete_task(id)?;
        if delete_files {
            if let Some(rec) = rec {
                let dir = Path::new(&rec.directory);
                if let Ok(final_path) = safe_join(dir, &rec.filename) {
                    let _ = std::fs::remove_file(final_path);
                }
                if let Ok(part_path) = safe_join(dir, &format!("{}.part", rec.filename)) {
                    let _ = std::fs::remove_file(part_path);
                }
            }
        }
        self.inner.emit(Event::Removed { id: id.to_string() });
        self.inner.schedule_notify.notify_waiters();
        Ok(())
    }

    pub async fn get_task(&self, id: &str) -> Option<TaskSnapshot> {
        let rec = self.inner.store.load_task(id).ok().flatten()?;
        Some(self.inner.snapshot_of(&rec))
    }

    pub async fn list_tasks(&self) -> Vec<TaskSnapshot> {
        let mut out: Vec<TaskSnapshot> = self
            .inner
            .store
            .list_tasks()
            .unwrap_or_default()
            .iter()
            .map(|r| self.inner.snapshot_of(r))
            .collect();
        out.sort_by_key(|s| s.created_at);
        out
    }

    pub async fn get_progress(&self, id: &str) -> Option<Progress> {
        let snap = self.get_task(id).await?;
        Some(Progress {
            downloaded: snap.downloaded,
            total: snap.total_size,
            percentage: snap.percentage(),
            speed_bps: snap.speed_bps,
            eta_secs: snap.eta_secs,
            connections: snap.connections,
        })
    }

    pub async fn set_priority(&self, id: &str, priority: Priority) -> Result<(), EngineError> {
        let slot = self.slot(id)?;
        slot.set_priority(priority);
        if let Some(mut rec) = self.inner.store.load_task(id)? {
            rec.priority = priority.as_i64();
            rec.updated_at = now_secs();
            self.inner.store.upsert_task(&rec)?;
        }
        self.emit_updated(id);
        self.inner.schedule_notify.notify_waiters();
        Ok(())
    }

    pub fn set_download_directory(&self, dir: impl Into<PathBuf>) {
        self.inner
            .settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .download_dir = dir.into();
    }

    pub fn download_directory(&self) -> PathBuf {
        self.inner.download_dir()
    }

    pub fn set_bandwidth_limit(&self, limit_bps: Option<u64>) {
        self.inner
            .settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .bandwidth_limit_bps = limit_bps;
        self.inner.limiter.set_rate(limit_bps);
    }

    pub fn bandwidth_limit(&self) -> Option<u64> {
        self.inner.bandwidth_limit()
    }

    /// Re-hash a completed file against the checksum recorded on the task.
    pub async fn verify_integrity(&self, id: &str) -> Result<VerifyReport, EngineError> {
        let rec = self
            .inner
            .store
            .load_task(id)?
            .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
        let raw = rec.checksum.clone().ok_or_else(|| {
            EngineError::InvalidRequest(format!("task {id} has no checksum recorded"))
        })?;
        let checksum = Checksum::parse(&raw)?;
        let path = safe_join(Path::new(&rec.directory), &rec.filename)?;
        if !path.exists() {
            return Err(EngineError::InvalidRequest(format!(
                "file not found: {}",
                path.display()
            )));
        }
        let report = tokio::task::spawn_blocking(move || ude_integrity::verify_file(&path, &checksum))
            .await
            .map_err(|e| EngineError::Internal(format!("checksum task failed: {e}")))??;
        Ok(report)
    }

    /// Wait until the task is no longer active (completed, failed, canceled or
    /// paused).
    pub async fn wait(&self, id: &str) -> Result<TaskSnapshot, EngineError> {
        loop {
            let snap = self
                .get_task(id)
                .await
                .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
            if matches!(
                snap.status,
                TaskStatus::Completed
                    | TaskStatus::Failed
                    | TaskStatus::Canceled
                    | TaskStatus::Paused
            ) {
                return Ok(snap);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Stop the scheduler and pause every running task, keeping their state.
    pub async fn shutdown(&self) -> Result<(), EngineError> {
        self.inner.shutdown.cancel();
        let slots: Vec<Arc<TaskSlot>> = lock(&self.inner.tasks).values().cloned().collect();
        for slot in &slots {
            let (changed, token) = slot.stop(TaskStatus::Paused);
            if let Some(t) = token {
                t.cancel();
            }
            if changed {
                if let Some(mut rec) = self.inner.store.load_task(&slot.id)? {
                    rec.status = TaskStatus::Paused.as_str().to_string();
                    rec.downloaded = slot.progress.downloaded().max(rec.downloaded);
                    rec.updated_at = now_secs();
                    self.inner.store.upsert_task(&rec)?;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        let handle = lock(&self.scheduler).take();
        if let Some(handle) = handle {
            handle.abort();
        }
        Ok(())
    }
}

async fn scheduler_loop(inner: Arc<Inner>, semaphore: Arc<Semaphore>) {
    loop {
        if inner.shutdown.is_cancelled() {
            return;
        }
        // Reserve a concurrency slot first, then choose the best queued task,
        // so a high-priority task queued while every slot is busy wins the next
        // free slot instead of a lower-priority one that was picked earlier.
        let permit = tokio::select! {
            _ = inner.shutdown.cancelled() => return,
            permit = semaphore.clone().acquire_owned() => permit,
        };
        let mut permit = match permit {
            Ok(p) => Some(p),
            Err(_) => return,
        };
        loop {
            if inner.shutdown.is_cancelled() {
                return;
            }
            let next = {
                let tasks = lock(&inner.tasks);
                let mut queue: Vec<(i64, i64, String)> = tasks
                    .values()
                    .filter(|s| s.status() == TaskStatus::Queued)
                    .map(|s| (s.priority().as_i64(), s.created_at, s.id.clone()))
                    .collect();
                queue.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
                queue.first().map(|(_, _, id)| id.clone())
            };
            match next {
                Some(id) => {
                    let Some(slot) = inner.slot(&id) else {
                        continue;
                    };
                    let token = CancellationToken::new();
                    if !slot.try_start(token.clone()) {
                        // Paused between the scan and the transition; pick again.
                        continue;
                    }
                    if let Ok(Some(rec)) = inner.store.load_task(&id) {
                        inner.emit(Event::Updated(inner.snapshot_of(&rec)));
                    }
                    let Some(owned) = permit.take() else {
                        return;
                    };
                    let run_inner = inner.clone();
                    let finish_inner = inner.clone();
                    tokio::spawn(async move {
                        let _permit = owned;
                        let outcome = runner::run_task(run_inner, &id, token).await;
                        finish_inner.finish_run(&id, outcome);
                    });
                    break;
                }
                None => {
                    tokio::select! {
                        _ = inner.shutdown.cancelled() => return,
                        _ = inner.schedule_notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                    }
                }
            }
        }
    }
}

/// Re-exported so embedders do not need to depend on the storage crate.
pub use ude_storage::SegmentRecord as StoredSegment;
