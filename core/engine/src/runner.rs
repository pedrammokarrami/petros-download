//! Task execution: probing, segmented transfer, single-stream fallback,
//! progress reporting, integrity verification and finalization.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;

use ude_integrity::Checksum;
use ude_net::backoff_delay;
use ude_protocols::{ProbeInfo, ProtocolAdapter};
use ude_security::sanitize_filename;
use ude_storage::{FileWriter, TaskRecord};

use crate::segmentation::{plan_segments, segments_cover, Claim, SegmentPool};
use crate::{
    now_secs, EngineError, Event, Inner, ProgressState, RateLimiter, RunOutcome, TaskSlot,
    TaskStatus,
};

/// Probe with exponential backoff. `Ok(None)` means the run was stopped while
/// waiting to retry (pause/cancel), which is not an error.
async fn probe_with_retry(
    adapter: &Arc<dyn ProtocolAdapter>,
    url: &Url,
    max_retries: u32,
    token: &CancellationToken,
) -> Result<Option<ProbeInfo>, EngineError> {
    let mut attempt = 0u32;
    loop {
        if token.is_cancelled() {
            return Ok(None);
        }
        match adapter.probe(url).await {
            Ok(info) => return Ok(Some(info)),
            Err(e) if e.is_transient() && attempt < max_retries => {
                attempt += 1;
                if !sleep_or_cancel(backoff_delay(attempt), token).await {
                    return Ok(None);
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

pub(crate) async fn run_task(
    inner: Arc<Inner>,
    id: &str,
    token: CancellationToken,
) -> Result<RunOutcome, EngineError> {
    let Some(slot) = inner.slot(id) else {
        return Err(EngineError::NotFound(id.to_string()));
    };
    let mut rec = inner
        .store
        .load_task(id)?
        .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
    let url = Url::parse(&rec.url)
        .map_err(|e| EngineError::InvalidRequest(format!("invalid URL '{}': {e}", rec.url)))?;
    let adapter = inner.registry.adapter_for(&url)?;

    // Always probe: it tells us the size and validators, and on a resume it
    // reveals that the remote file changed since the segments were recorded.
    let Some(probe) = probe_with_retry(&adapter, &url, inner.cfg.net.max_retries, &token).await?
    else {
        return Ok(stop_outcome(&slot));
    };

    let mut reset = false;
    if let (Some(old), Some(new)) = (rec.etag.as_deref(), probe.etag.as_deref()) {
        if old != new {
            reset = true;
        }
    }
    if let (Some(old), Some(new)) = (rec.total_size, probe.total_size) {
        if old != new {
            reset = true;
        }
    }
    if reset {
        rec.downloaded = 0;
        rec.total_size = probe.total_size;
        inner.store.replace_segments(&rec.id, &[])?;
    }
    rec.final_url = Some(probe.final_url.clone());
    rec.etag = probe.etag.clone().or(rec.etag);
    rec.last_modified = probe.last_modified.clone().or(rec.last_modified);
    rec.total_size = probe.total_size.or(rec.total_size);
    rec.range_supported = Some(probe.range_supported);
    // A server-provided filename replaces the placeholder used when the URL
    // itself carried no name, and replaces manifest names for stream adapters.
    if rec.filename == "download"
        || !rec.filename.contains('.')
        || rec.filename.ends_with(".m3u8")
        || rec.filename.ends_with(".mpd")
    {
        if let Some(name) = &probe.filename {
            rec.filename = sanitize_filename(name);
        }
    }
    rec.updated_at = now_secs();
    inner.store.upsert_task(&rec)?;

    let directory = PathBuf::from(&rec.directory);
    let data_path = directory.join(format!("{}.part", rec.filename));
    let final_path = directory.join(&rec.filename);
    let total = rec.total_size;

    if probe.range_supported {
        if let Some(total) = total {
            return run_ranged(
                inner, slot, rec, adapter, url, total, data_path, final_path, token,
            )
            .await;
        }
    }
    run_stream(
        inner, slot, rec, adapter, url, total, data_path, final_path, token,
    )
    .await
}

fn stop_outcome(slot: &TaskSlot) -> RunOutcome {
    if slot.status() == TaskStatus::Canceled {
        RunOutcome::Canceled
    } else {
        RunOutcome::Paused
    }
}

async fn sleep_or_cancel(dur: Duration, token: &CancellationToken) -> bool {
    tokio::select! {
        _ = token.cancelled() => false,
        _ = tokio::time::sleep(dur) => true,
    }
}

async fn sleep_or_stop(
    dur: Duration,
    token: &CancellationToken,
    fail: &CancellationToken,
) -> bool {
    tokio::select! {
        _ = token.cancelled() => false,
        _ = fail.cancelled() => false,
        _ = tokio::time::sleep(dur) => true,
    }
}

fn persist_downloaded(inner: &Inner, task_id: &str, downloaded: u64) -> Result<(), EngineError> {
    if let Some(mut rec) = inner.store.load_task(task_id)? {
        rec.downloaded = downloaded;
        rec.updated_at = now_secs();
        inner.store.upsert_task(&rec)?;
    }
    Ok(())
}

async fn verify_checksum(rec: &TaskRecord, data_path: &Path) -> Result<(), EngineError> {
    let Some(raw) = &rec.checksum else {
        return Ok(());
    };
    let checksum = Checksum::parse(raw)?;
    let path = data_path.to_path_buf();
    let report =
        tokio::task::spawn_blocking(move || ude_integrity::verify_file(&path, &checksum)).await;
    let report = match report {
        Ok(inner) => inner?,
        Err(e) => return Err(EngineError::Internal(format!("checksum task failed: {e}"))),
    };
    if report.matches {
        Ok(())
    } else {
        Err(EngineError::IntegrityMismatch {
            expected: report.expected,
            actual: report.actual,
        })
    }
}

fn spawn_monitor(
    inner: Arc<Inner>,
    task_id: String,
    slot: Arc<TaskSlot>,
    progress: Arc<ProgressState>,
    pool: Option<Arc<SegmentPool>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_bytes = progress.downloaded();
        let mut last_at = Instant::now();
        let mut tick: u32 = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let now = Instant::now();
            let bytes = progress.downloaded();
            let dt = now.duration_since(last_at).as_secs_f64().max(0.001);
            let instant_bps = (bytes.saturating_sub(last_bytes) as f64 / dt) as u64;
            last_bytes = bytes;
            last_at = now;
            let snapshot = slot.sample(instant_bps, bytes, progress.total(), progress.connections());
            let _ = inner.events.send(Event::Progress {
                id: task_id.clone(),
                progress: snapshot,
            });
            tick = tick.wrapping_add(1);
            if tick % 4 == 0 {
                inner.persist_progress(&task_id, bytes, pool.as_deref());
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Segmented (ranged) download
// ---------------------------------------------------------------------------

struct RangedCtx {
    adapter: Arc<dyn ProtocolAdapter>,
    url: Url,
    pool: Arc<SegmentPool>,
    writer: Arc<FileWriter>,
    progress: Arc<ProgressState>,
    limiter: Arc<RateLimiter>,
    max_retries: u32,
}

#[allow(clippy::too_many_arguments)]
async fn run_ranged(
    inner: Arc<Inner>,
    slot: Arc<TaskSlot>,
    rec: TaskRecord,
    adapter: Arc<dyn ProtocolAdapter>,
    url: Url,
    total: u64,
    data_path: PathBuf,
    final_path: PathBuf,
    token: CancellationToken,
) -> Result<RunOutcome, EngineError> {
    let connections = rec
        .connections
        .unwrap_or(inner.cfg.default_connections)
        .clamp(1, inner.cfg.max_connections.max(1));
    let min_seg = inner.cfg.min_segment_size.max(1024);

    let mut records = inner.store.load_segments(&rec.id)?;
    if !segments_cover(&records, total) {
        records = plan_segments(total, connections as usize, min_seg);
        inner.store.replace_segments(&rec.id, &records)?;
    }
    let pool = Arc::new(SegmentPool::from_records(
        records.clone(),
        min_seg * 2,
        total,
    ));
    let writer = Arc::new(FileWriter::open(&data_path, Some(total))?);
    let progress = slot.progress.clone();
    progress.set_total(Some(total));
    progress.set_downloaded(pool.downloaded());

    let workers = if records.is_empty() {
        0
    } else {
        (connections as usize).min(records.len()).max(1)
    };
    progress.set_connections(workers as u32);

    let ctx = Arc::new(RangedCtx {
        adapter,
        url,
        pool: pool.clone(),
        writer: writer.clone(),
        progress: progress.clone(),
        limiter: inner.limiter.clone(),
        max_retries: inner.cfg.net.max_retries,
    });
    let monitor = spawn_monitor(
        inner.clone(),
        rec.id.clone(),
        slot.clone(),
        progress.clone(),
        Some(pool.clone()),
    );

    let fail = CancellationToken::new();
    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let ctx = ctx.clone();
        let token = token.clone();
        let fail = fail.clone();
        handles.push(tokio::spawn(
            async move { worker(&ctx, &token, &fail).await },
        ));
    }

    let mut first_err: Option<EngineError> = None;
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
                fail.cancel();
            }
            Err(join_err) => {
                if first_err.is_none() {
                    first_err = Some(EngineError::Internal(format!(
                        "download worker stopped unexpectedly: {join_err}"
                    )));
                }
                fail.cancel();
            }
        }
    }
    monitor.abort();

    // Persist the exact segment table before deciding the outcome, so a crash
    // right after this point still resumes correctly.
    inner.store.save_segments(&rec.id, &pool.records())?;
    let downloaded = pool.downloaded();
    progress.set_downloaded(downloaded);
    persist_downloaded(&inner, &rec.id, downloaded)?;

    if let Some(e) = first_err {
        return Err(e);
    }
    if token.is_cancelled() {
        return Ok(stop_outcome(&slot));
    }
    if !pool.is_complete() {
        return Err(EngineError::Internal(format!(
            "download stopped with {} of {} bytes outstanding",
            total.saturating_sub(downloaded),
            total
        )));
    }

    writer.sync()?;
    verify_checksum(&rec, &data_path).await?;
    std::fs::rename(&data_path, &final_path)?;
    persist_downloaded(&inner, &rec.id, total)?;
    Ok(RunOutcome::Completed)
}

async fn worker(
    ctx: &Arc<RangedCtx>,
    token: &CancellationToken,
    fail: &CancellationToken,
) -> Result<(), EngineError> {
    loop {
        if token.is_cancelled() || fail.is_cancelled() {
            return Ok(());
        }
        match ctx.pool.claim() {
            Claim::Segment(idx) => {
                if let Err(e) = download_segment(ctx, idx, token, fail).await {
                    ctx.pool.release(idx);
                    return Err(e);
                }
            }
            Claim::Done => return Ok(()),
            Claim::Wait => {
                let notified = ctx.pool.notify().notified();
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    _ = fail.cancelled() => return Ok(()),
                    _ = notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        }
    }
}

async fn download_segment(
    ctx: &RangedCtx,
    idx: u32,
    token: &CancellationToken,
    fail: &CancellationToken,
) -> Result<(), EngineError> {
    let mut attempt = 0u32;
    loop {
        if token.is_cancelled() || fail.is_cancelled() {
            return Ok(());
        }
        let Some((pos, end)) = ctx.pool.remaining(idx) else {
            ctx.pool.finish(idx);
            return Ok(());
        };
        let fetched = match ctx.adapter.fetch(&ctx.url, Some((pos, end))).await {
            Ok(f) => f,
            Err(e) if e.is_transient() && attempt < ctx.max_retries => {
                attempt += 1;
                if !sleep_or_stop(backoff_delay(attempt), token, fail).await {
                    return Ok(());
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let mut stream = fetched.stream;
        let mut offset = pos;
        let mut stream_error = None;
        loop {
            let next = tokio::select! {
                _ = token.cancelled() => return Ok(()),
                _ = fail.cancelled() => return Ok(()),
                item = stream.next() => item,
            };
            let Some(item) = next else {
                break;
            };
            let bytes = match item {
                Ok(b) => b,
                Err(e) => {
                    stream_error = Some(e);
                    break;
                }
            };
            if bytes.is_empty() {
                continue;
            }
            // The segment end can shrink while we stream (another worker stole
            // its tail), so never write past the current end.
            let Some(current_end) = ctx.pool.end_of(idx) else {
                return Ok(());
            };
            let allowed = (current_end + 1)
                .saturating_sub(offset)
                .min(bytes.len() as u64) as usize;
            if allowed == 0 {
                ctx.pool.finish(idx);
                return Ok(());
            }
            ctx.writer.write_at(&bytes[..allowed], offset)?;
            ctx.pool.add_written(idx, allowed as u64);
            ctx.progress.add_downloaded(allowed as u64);
            ctx.limiter.consume(allowed as u64, token).await;
            offset += allowed as u64;
            if offset > current_end {
                ctx.pool.finish(idx);
                return Ok(());
            }
        }

        // The body ended before the segment did: either the server closed the
        // connection early or we were shrunk. Re-check the pool to find out.
        let Some((next_pos, _)) = ctx.pool.remaining(idx) else {
            ctx.pool.finish(idx);
            return Ok(());
        };
        attempt += 1;
        if let Some(e) = stream_error {
            if !e.is_transient() || attempt > ctx.max_retries {
                return Err(e.into());
            }
        } else if attempt > ctx.max_retries {
            return Err(EngineError::Network(format!(
                "connection kept closing early at byte {next_pos}"
            )));
        }
        if !sleep_or_stop(backoff_delay(attempt), token, fail).await {
            return Ok(());
        }
    }
}

// ---------------------------------------------------------------------------
// Single-stream fallback (unknown size, or server ignores byte ranges)
// ---------------------------------------------------------------------------

enum StreamEnd {
    Complete(u64),
    Stopped(u64),
}

#[allow(clippy::too_many_arguments)]
async fn run_stream(
    inner: Arc<Inner>,
    slot: Arc<TaskSlot>,
    rec: TaskRecord,
    adapter: Arc<dyn ProtocolAdapter>,
    url: Url,
    total: Option<u64>,
    data_path: PathBuf,
    final_path: PathBuf,
    token: CancellationToken,
) -> Result<RunOutcome, EngineError> {
    let progress = slot.progress.clone();
    progress.set_total(total);
    progress.set_downloaded(0);
    progress.set_connections(1);
    inner.store.replace_segments(&rec.id, &[])?;

    let writer = Arc::new(FileWriter::open(&data_path, None)?);
    writer.truncate(0)?;
    let monitor = spawn_monitor(
        inner.clone(),
        rec.id.clone(),
        slot.clone(),
        progress.clone(),
        None,
    );
    let outcome = stream_body(&inner, &adapter, &url, &writer, &progress, total, &token).await;
    monitor.abort();

    match outcome {
        Ok(StreamEnd::Complete(offset)) => {
            writer.sync()?;
            verify_checksum(&rec, &data_path).await?;
            std::fs::rename(&data_path, &final_path)?;
            persist_downloaded(&inner, &rec.id, offset)?;
            Ok(RunOutcome::Completed)
        }
        Ok(StreamEnd::Stopped(offset)) => {
            persist_downloaded(&inner, &rec.id, offset)?;
            Ok(stop_outcome(&slot))
        }
        Err(e) => {
            persist_downloaded(&inner, &rec.id, progress.downloaded())?;
            Err(e)
        }
    }
}

async fn stream_body(
    inner: &Inner,
    adapter: &Arc<dyn ProtocolAdapter>,
    url: &Url,
    writer: &Arc<FileWriter>,
    progress: &Arc<ProgressState>,
    total: Option<u64>,
    token: &CancellationToken,
) -> Result<StreamEnd, EngineError> {
    let max_retries = inner.cfg.net.max_retries;
    let mut attempt = 0u32;
    'restart: loop {
        if token.is_cancelled() {
            return Ok(StreamEnd::Stopped(progress.downloaded()));
        }
        let fetched = match adapter.fetch(url, None).await {
            Ok(f) => f,
            Err(e) if e.is_transient() && attempt < max_retries => {
                attempt += 1;
                if !sleep_or_cancel(backoff_delay(attempt), token).await {
                    return Ok(StreamEnd::Stopped(progress.downloaded()));
                }
                continue 'restart;
            }
            Err(e) => return Err(e.into()),
        };
        let total = total.or(fetched.total_size);
        if let Some(t) = total {
            progress.set_total(Some(t));
        }
        let mut stream = fetched.stream;
        // Without reliable byte ranges a retry restarts the body from byte 0.
        writer.truncate(0)?;
        progress.set_downloaded(0);
        let mut offset = 0u64;
        loop {
            let item = tokio::select! {
                _ = token.cancelled() => return Ok(StreamEnd::Stopped(offset)),
                item = stream.next() => item,
            };
            let Some(item) = item else {
                break;
            };
            match item {
                Ok(bytes) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    writer.write_at(&bytes, offset)?;
                    offset += bytes.len() as u64;
                    progress.set_downloaded(offset);
                    inner.limiter.consume(bytes.len() as u64, token).await;
                }
                Err(e) => {
                    if e.is_transient() && attempt < max_retries {
                        attempt += 1;
                        if !sleep_or_cancel(backoff_delay(attempt), token).await {
                            return Ok(StreamEnd::Stopped(offset));
                        }
                        continue 'restart;
                    }
                    return Err(e.into());
                }
            }
        }
        if let Some(t) = total {
            if offset < t {
                attempt += 1;
                if attempt <= max_retries {
                    if !sleep_or_cancel(backoff_delay(attempt), token).await {
                        return Ok(StreamEnd::Stopped(offset));
                    }
                    continue 'restart;
                }
                return Err(EngineError::Network(format!(
                    "connection closed early at byte {offset} of {t}"
                )));
            }
        }
        return Ok(StreamEnd::Complete(offset));
    }
}
