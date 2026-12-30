//! Zero-copy shared-memory event buffer for multi-core parallel backtests.
//!
//! When running parallel strategies, assets, parameter grids, or time segments
//! across `N` worker threads, decoding the archive `N` separate times wastes
//! both disk bandwidth and CPU. [`SharedEventBuffer`] decodes the archive
//! (`.bkbin` or `.jsonl`) once into an immutable `Arc<Vec<TimedEvent>>` and
//! hands each worker a zero-copy [`SliceDataSource`] cursor over its assigned
//! index range.
//!
//! Archives larger than [`SHARED_PRELOAD_MAX_BYTES`] return `Ok(None)` from
//! [`SharedEventBuffer::try_load`] so callers fall back cleanly to streaming
//! per-worker replay without risking OOM on multi-gigabyte corpora.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use crate::data_source::{
    DataSource, SourceStats, TimedEvent, is_bkbin_file, open_replay_auto, resolve_segment_paths,
};
use crate::engine::DataEvent;

/// On-disk byte ceiling for preloading an archive into shared worker RAM
/// (512 MiB). Covers `.bkbin` files up to ~3M+ L2 events while protecting
/// multi-GB raw JSONL archives from excessive memory usage.
pub const SHARED_PRELOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Immutable in-memory replay buffer shared across parallel backtest workers.
#[derive(Debug, Clone)]
pub struct SharedEventBuffer {
    events: Arc<Vec<TimedEvent>>,
    malformed_lines: u64,
    label: String,
}

/// Round-aligned time-segment plan anchored directly to indices in a
/// [`SharedEventBuffer`].
#[derive(Debug, Clone)]
pub struct SharedTimeSegmentPlan {
    pub index: usize,
    pub warmup_start_ms: i64,
    pub own_start_ms: i64,
    pub own_end_ms: i64,
    pub start_idx: usize,
    pub is_last: bool,
}

impl SharedEventBuffer {
    /// Load `archive` once into shared memory if its on-disk size is within
    /// [`SHARED_PRELOAD_MAX_BYTES`]. Returns `Ok(None)` if the archive exceeds
    /// the ceiling so callers can fall back to streaming disk replay.
    pub fn try_load(archive: &Path) -> Result<Option<Self>, String> {
        let total_bytes = archive_disk_bytes(archive)?;
        if total_bytes > SHARED_PRELOAD_MAX_BYTES {
            return Ok(None);
        }
        let mut src = open_replay_auto(&archive.to_string_lossy())?;
        let label = src.describe();
        let mut events = Vec::new();
        while let Some(te) = src.next_event() {
            events.push(te);
        }
        let stats = src.stats();
        Ok(Some(Self {
            events: Arc::new(events),
            malformed_lines: stats.malformed_lines,
            label,
        }))
    }

    /// Build a shared buffer directly from an already-decoded event vector.
    pub fn from_events(events: Vec<TimedEvent>, label: impl Into<String>) -> Self {
        Self {
            events: Arc::new(events),
            malformed_lines: 0,
            label: label.into(),
        }
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Full-stream zero-copy [`SliceDataSource`] over all events in the buffer.
    pub fn full_source(&self) -> SliceDataSource {
        SliceDataSource {
            events: Arc::clone(&self.events),
            cursor: 0,
            end: self.events.len(),
            stop_after_ms: None,
            malformed_lines: self.malformed_lines,
            emitted: 0,
            out_of_order: 0,
            spots: 0,
            last_at_ms: None,
            label: self.label.clone(),
        }
    }

    /// Windowed zero-copy [`SliceDataSource`] over `range`, optionally halting
    /// once `at_ms > stop_after_ms`.
    pub fn slice(
        &self,
        range: Range<usize>,
        stop_after_ms: Option<i64>,
        label: String,
    ) -> SliceDataSource {
        let len = self.events.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        SliceDataSource {
            events: Arc::clone(&self.events),
            cursor: start,
            end,
            stop_after_ms,
            malformed_lines: 0,
            emitted: 0,
            out_of_order: 0,
            spots: 0,
            last_at_ms: None,
            label,
        }
    }

    /// Partition `RoundMarkets` boundaries in memory into up to `segments`
    /// balanced plans with at least `warmup_ms` of history before each
    /// segment's owned window. Works identically for `.bkbin` and `.jsonl`.
    pub fn plan_time_segments(
        &self,
        segments: usize,
        warmup_ms: i64,
    ) -> Vec<SharedTimeSegmentPlan> {
        if self.events.is_empty() || segments <= 1 {
            return Vec::new();
        }
        let mut first_at_ms = 0i64;
        let mut last_at_ms = 0i64;
        let mut markers: Vec<(usize, i64)> = Vec::new();

        for (idx, te) in self.events.iter().enumerate() {
            if first_at_ms == 0 || te.at_ms < first_at_ms {
                first_at_ms = te.at_ms;
            }
            if te.at_ms > last_at_ms {
                last_at_ms = te.at_ms;
            }
            if matches!(te.event, DataEvent::RoundMarkets { .. }) {
                if let Some((_, prev_ms)) = markers.last()
                    && te.at_ms.saturating_sub(*prev_ms) < 5_000
                {
                    continue;
                }
                markers.push((idx, te.at_ms));
            }
        }

        let m = markers.len();
        let target = segments.min(m);
        if target <= 1 {
            return Vec::new();
        }

        let mut plans = Vec::with_capacity(target);
        for s in 0..target {
            let own_idx = (s * m) / target;
            let end_idx = ((s + 1) * m) / target;
            let own_start_ms = if s == 0 {
                first_at_ms
            } else {
                markers[own_idx].1
            };
            let is_last = s + 1 == target;
            let own_end_ms = if is_last {
                last_at_ms
            } else {
                markers[end_idx].1
            };
            let (warmup_start_ms, start_idx) = if s == 0 {
                (first_at_ms, 0)
            } else {
                let target_warm = own_start_ms.saturating_sub(warmup_ms.max(0));
                let mut w_idx = own_idx;
                while w_idx > 0 && markers[w_idx].1 > target_warm {
                    w_idx -= 1;
                }
                (markers[w_idx].1, markers[w_idx].0)
            };
            plans.push(SharedTimeSegmentPlan {
                index: s,
                warmup_start_ms,
                own_start_ms,
                own_end_ms,
                start_idx,
                is_last,
            });
        }
        plans
    }
}

/// Zero-copy [`DataSource`] cursor over a shared `Arc<Vec<TimedEvent>>`.
pub struct SliceDataSource {
    events: Arc<Vec<TimedEvent>>,
    cursor: usize,
    end: usize,
    stop_after_ms: Option<i64>,
    malformed_lines: u64,
    emitted: u64,
    out_of_order: u64,
    spots: u64,
    last_at_ms: Option<i64>,
    label: String,
}

impl DataSource for SliceDataSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        if self.cursor >= self.end {
            return None;
        }
        let te = &self.events[self.cursor];
        if let Some(limit) = self.stop_after_ms
            && te.at_ms > limit
        {
            self.cursor = self.end;
            return None;
        }
        self.cursor += 1;
        if matches!(te.event, DataEvent::Spot { .. }) {
            self.spots += 1;
        }
        if let Some(prev) = self.last_at_ms
            && te.at_ms < prev
        {
            self.out_of_order += 1;
        }
        self.last_at_ms = Some(te.at_ms.max(self.last_at_ms.unwrap_or(te.at_ms)));
        self.emitted += 1;
        Some(te.clone())
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    fn stats(&self) -> SourceStats {
        SourceStats {
            events: self.emitted,
            malformed_lines: self.malformed_lines,
            out_of_order_events: self.out_of_order,
            spot_events: self.spots,
        }
    }
}

fn archive_disk_bytes(archive: &Path) -> Result<u64, String> {
    if is_bkbin_file(archive) {
        let meta = std::fs::metadata(archive)
            .map_err(|e| format!("cannot stat {}: {e}", archive.display()))?;
        return Ok(meta.len());
    }
    let paths = resolve_segment_paths(archive)?;
    let mut total = 0u64;
    for p in paths {
        let meta =
            std::fs::metadata(&p).map_err(|e| format!("cannot stat {}: {e}", p.display()))?;
        total = total.saturating_add(meta.len());
    }
    Ok(total)
}
