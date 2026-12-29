//! Dynamic segmentation.
//!
//! The engine never assumes that more connections mean more speed. A file is
//! split into a small number of segments (bounded by the file size and the
//! connection limit), and workers *steal* unfinished work: whenever a worker
//! has nothing to do while another connection is still draining a large
//! segment, the largest in-flight segment is cut in half and its tail is
//! handed to the idle worker. That is the whole adaptive algorithm: fast
//! connections end up carrying more of the file, slow ones less, and a worker
//! that finishes early is immediately useful again.

use std::sync::Mutex;
use tokio::sync::Notify;
use ude_storage::SegmentRecord;

/// Number of initial segments for `total` bytes.
///
/// Segments are never smaller than `min_segment_size` doubling (a segment
/// smaller than that is not worth a round trip), and never more than
/// `connections`, so small files use one connection.
pub fn initial_segment_count(total: u64, connections: usize, min_segment_size: u64) -> usize {
    if total == 0 {
        return 0;
    }
    let min = min_segment_size.max(1);
    let useful = (total / min).max(1) as usize;
    connections.clamp(1, 64).min(useful).max(1)
}

/// Build an initial contiguous segment plan covering `0..=total-1`.
pub fn plan_segments(total: u64, connections: usize, min_segment_size: u64) -> Vec<SegmentRecord> {
    let count = initial_segment_count(total, connections, min_segment_size) as u64;
    if count == 0 {
        return Vec::new();
    }
    let chunk = total / count;
    let mut segments = Vec::with_capacity(count as usize);
    let mut start = 0u64;
    for i in 0..count {
        let end = if i + 1 == count {
            total - 1
        } else {
            start + chunk - 1
        };
        segments.push(SegmentRecord {
            idx: i as u32,
            start,
            end,
            written: 0,
            done: false,
        });
        start = end + 1;
    }
    segments
}

/// True when `segments` tile `0..total-1` with no gap or overlap.
pub fn segments_cover(segments: &[SegmentRecord], total: u64) -> bool {
    if total == 0 {
        return segments.is_empty();
    }
    if segments.is_empty() {
        return false;
    }
    let mut sorted = segments.to_vec();
    sorted.sort_by_key(|s| s.start);
    let mut expected = 0u64;
    for s in &sorted {
        if s.start != expected || s.end < s.start || s.end >= total {
            return false;
        }
        expected = s.end + 1;
    }
    expected == total
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seg {
    idx: u32,
    start: u64,
    end: u64,
    written: u64,
    done: bool,
    claimed: bool,
}

impl Seg {
    fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    fn position(&self) -> u64 {
        self.start + self.written
    }

    fn remaining(&self) -> u64 {
        (self.end + 1).saturating_sub(self.position())
    }
}

/// What a worker should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Work on this segment.
    Segment(u32),
    /// Every byte of the file is on disk.
    Done,
    /// Other workers own the remaining work; wait for a notification.
    Wait,
}

pub struct SegmentPool {
    segs: Mutex<Vec<Seg>>,
    notify: Notify,
    min_split: u64,
    total: u64,
}

impl SegmentPool {
    /// Build a pool from persisted records. `min_split` is the smallest tail
    /// worth splitting off (twice `min_segment_size`).
    pub fn from_records(records: Vec<SegmentRecord>, min_split: u64, total: u64) -> Self {
        let segs = records
            .into_iter()
            .map(|r| Seg {
                idx: r.idx,
                start: r.start,
                end: r.end,
                written: r.written.min(r.length()),
                done: r.done || (r.written >= r.length() && r.length() > 0),
                claimed: false,
            })
            .collect();
        Self {
            segs: Mutex::new(segs),
            notify: Notify::new(),
            min_split: min_split.max(2),
            total,
        }
    }

    pub fn notify(&self) -> &Notify {
        &self.notify
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Claim work: a free segment, else the tail of the largest in-flight
    /// segment (work stealing), else wait, else done.
    pub fn claim(&self) -> Claim {
        let mut segs = self.lock();
        if let Some(seg) = segs.iter_mut().find(|s| !s.done && !s.claimed) {
            seg.claimed = true;
            return Claim::Segment(seg.idx);
        }
        let victim = segs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.claimed && !s.done && s.remaining() >= self.min_split * 2)
            .max_by_key(|(_, s)| s.remaining())
            .map(|(i, _)| i);
        if let Some(i) = victim {
            let (start, end, written) = {
                let s = &segs[i];
                (s.start, s.end, s.written)
            };
            let pos = start + written;
            let remaining = end + 1 - pos;
            let split = pos + remaining / 2;
            let new_idx = segs.iter().map(|s| s.idx).max().unwrap_or(0) + 1;
            segs[i].end = split - 1;
            segs.push(Seg {
                idx: new_idx,
                start: split,
                end,
                written: 0,
                done: false,
                claimed: true,
            });
            return Claim::Segment(new_idx);
        }
        if segs.iter().all(|s| s.done) {
            Claim::Done
        } else {
            Claim::Wait
        }
    }

    /// Bytes not yet accounted for in segment `idx`, as `(position, end)`.
    /// `None` means the segment is finished.
    pub fn remaining(&self, idx: u32) -> Option<(u64, u64)> {
        let segs = self.lock();
        let seg = segs.iter().find(|s| s.idx == idx)?;
        if seg.done || seg.remaining() == 0 {
            None
        } else {
            Some((seg.position(), seg.end))
        }
    }

    /// Current inclusive end of segment `idx` (it can shrink when stolen).
    pub fn end_of(&self, idx: u32) -> Option<u64> {
        self.lock().iter().find(|s| s.idx == idx).map(|s| s.end)
    }

    /// Account for `bytes` written at the segment's current position.
    pub fn add_written(&self, idx: u32, bytes: u64) {
        let mut segs = self.lock();
        if let Some(seg) = segs.iter_mut().find(|s| s.idx == idx) {
            seg.written = (seg.written + bytes).min(seg.len());
        }
    }

    /// Mark a segment complete and wake waiting workers.
    pub fn finish(&self, idx: u32) {
        {
            let mut segs = self.lock();
            if let Some(seg) = segs.iter_mut().find(|s| s.idx == idx) {
                seg.written = seg.len();
                seg.done = true;
                seg.claimed = false;
            }
        }
        self.notify.notify_waiters();
    }

    /// Give a segment back without finishing it (worker stopped).
    pub fn release(&self, idx: u32) {
        {
            let mut segs = self.lock();
            if let Some(seg) = segs.iter_mut().find(|s| s.idx == idx) {
                seg.claimed = false;
            }
        }
        self.notify.notify_waiters();
    }

    pub fn downloaded(&self) -> u64 {
        self.lock().iter().map(|s| s.written).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.lock().iter().all(|s| s.done)
    }

    pub fn records(&self) -> Vec<SegmentRecord> {
        let mut segs = self.lock();
        segs.sort_by_key(|s| s.idx);
        segs.iter()
            .map(|s| SegmentRecord {
                idx: s.idx,
                start: s.start,
                end: s.end,
                written: s.written,
                done: s.done,
            })
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Seg>> {
        self.segs.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_files_use_one_segment() {
        assert_eq!(initial_segment_count(0, 8, 1_000_000), 0);
        assert_eq!(initial_segment_count(500, 8, 1_000_000), 1);
        assert_eq!(initial_segment_count(10_000_000, 8, 1_000_000), 8);
        assert_eq!(initial_segment_count(10_000_000, 100, 1_000_000), 10);
        assert_eq!(initial_segment_count(10_000_000, 0, 1_000_000), 1);
    }

    #[test]
    fn plan_tiles_the_file_without_gaps() {
        let plan = plan_segments(10_000_003, 4, 1_000_000);
        assert_eq!(plan.len(), 4);
        assert!(segments_cover(&plan, 10_000_003));
        assert_eq!(plan[0].start, 0);
        assert_eq!(plan.last().unwrap().end, 10_000_002);
        for w in plan.windows(2) {
            assert_eq!(w[0].end + 1, w[1].start);
        }
        let single = plan_segments(1000, 8, 1_000_000);
        assert_eq!(single.len(), 1);
        assert_eq!((single[0].start, single[0].end), (0, 999));
        assert!(plan_segments(0, 8, 1_000_000).is_empty());
    }

    #[test]
    fn pool_hands_out_segments_then_splits_inflight_work() {
        let plan = plan_segments(8_000_000, 2, 1_000_000);
        let pool = SegmentPool::from_records(plan, 2_000_000, 8_000_000);
        assert_eq!(pool.claim(), Claim::Segment(0));
        assert_eq!(pool.claim(), Claim::Segment(1));
        // Both segments are claimed; the largest in-flight one is cut in half.
        assert_eq!(pool.claim(), Claim::Segment(2));
        let records = pool.records();
        assert_eq!(records.len(), 3);
        assert!(segments_cover(&records, 8_000_000));
        let thief = records.iter().find(|r| r.idx == 2).unwrap();
        assert_eq!((thief.start, thief.end), (6_000_000, 7_999_999));
        let victim = records.iter().find(|r| r.idx == 1).unwrap();
        assert_eq!((victim.start, victim.end), (4_000_000, 5_999_999));
        // Segment 0 can still be split once; then every segment is too small.
        assert_eq!(pool.claim(), Claim::Segment(3));
        assert_eq!(pool.claim(), Claim::Wait);
    }

    #[test]
    fn a_shrunk_victim_is_capped_by_its_new_end() {
        let plan = plan_segments(8_000_000, 2, 1_000_000);
        let pool = SegmentPool::from_records(plan, 2_000_000, 8_000_000);
        assert_eq!(pool.claim(), Claim::Segment(0));
        assert_eq!(pool.claim(), Claim::Segment(1));
        pool.add_written(0, 500_000);
        // Segment 1 is now the largest in-flight one and gets cut in half.
        assert_eq!(pool.claim(), Claim::Segment(2));
        // Segment 1 (the largest in-flight one) was cut in half; segment 0 was
        // only partially written and keeps its end.
        assert_eq!(pool.end_of(1), Some(5_999_999));
        assert_eq!(pool.remaining(0), Some((500_000, 3_999_999)));
        assert_eq!(pool.remaining(1), Some((4_000_000, 5_999_999)));
        // Writing past the shrunk end cannot inflate the total.
        pool.add_written(1, 10_000_000);
        assert_eq!(pool.remaining(1), None);
        assert_eq!(pool.downloaded(), 500_000 + 2_000_000);
    }

    #[test]
    fn pool_reports_done_only_when_every_byte_is_written() {
        let plan = plan_segments(100, 4, 1000);
        let pool = SegmentPool::from_records(plan, 2000, 100);
        assert_eq!(pool.claim(), Claim::Segment(0));
        pool.add_written(0, 40);
        assert_eq!(pool.remaining(0), Some((40, 99)));
        assert_eq!(pool.downloaded(), 40);
        pool.add_written(0, 60);
        pool.finish(0);
        assert_eq!(pool.downloaded(), 100);
        assert!(pool.is_complete());
        assert_eq!(pool.remaining(0), None);
        // A finished pool has nothing to hand out.
        assert_eq!(pool.claim(), Claim::Done);
    }

    #[test]
    fn resumed_pool_continues_from_persisted_written_bytes() {
        let mut plan = plan_segments(4_000_000, 2, 1_000_000);
        plan[0].written = 1_500_000;
        plan[1].done = true;
        plan[1].written = plan[1].length();
        let pool = SegmentPool::from_records(plan, 2_000_000, 4_000_000);
        assert_eq!(pool.downloaded(), 1_500_000 + 2_000_000);
        assert_eq!(pool.remaining(0), Some((1_500_000, 1_999_999)));
        assert_eq!(pool.remaining(1), None);
    }
}
