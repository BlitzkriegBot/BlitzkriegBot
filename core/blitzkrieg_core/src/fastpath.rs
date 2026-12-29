//! Blitzkrieg Fast-Path Pipeline — unified, mode-agnostic hot-path latency
//! telemetry and control/data-plane observability backbone.
//!
//! Tracks rolling `p50 / p95 / p99 / max` microsecond budgets across every
//! critical trading stage with fixed inline ring buffers (zero heap allocation
//! on the hot path):
//! - `bookIngestUs`: market-book ingest duration (host -> engine)
//! - `spotIngestUs`: spot-tick ingest duration (host -> engine)
//! - `coreLockWaitUs`: wait time to acquire the shared `Core` mutex on hot paths
//! - `evalCycleUs`: strategy evaluation + routing + risk admission cycle time
//! - `exitCheckUs`: event-driven TP/SL & hedge check cycle time
//! - `orderQueueWaitUs`: time from order admission to executor drain
//! - `venueAckRttUs`: monotonic round-trip from executor drain to venue ack/reject
//!
//! Also tracks atomic counters for stale-tick drops and lock-free `ReadCache`
//! offload efficiency so local software jitter is cleanly separated from
//! external network / venue RTT.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Rolling sample window per stage (256 samples = 2 KiB inline, zero heap churn).
const RING_CAPACITY: usize = 256;

/// Cap on tracked in-flight order dispatch timestamps so 7x24 runs stay bounded.
const IN_FLIGHT_DISPATCH_CAP: usize = 256;

#[derive(Debug)]
struct LatencyRing {
    samples: [u64; RING_CAPACITY],
    cursor: usize,
    len: usize,
    count: u64,
    max_us: u64,
}

impl Default for LatencyRing {
    fn default() -> Self {
        Self {
            samples: [0; RING_CAPACITY],
            cursor: 0,
            len: 0,
            count: 0,
            max_us: 0,
        }
    }
}

impl LatencyRing {
    #[inline]
    fn record(&mut self, value_us: u64) {
        self.samples[self.cursor] = value_us;
        self.cursor = (self.cursor + 1) % RING_CAPACITY;
        if self.len < RING_CAPACITY {
            self.len += 1;
        }
        self.count = self.count.saturating_add(1);
        if value_us > self.max_us {
            self.max_us = value_us;
        }
    }

    fn snapshot(&self) -> StageLatencySnapshot {
        if self.len == 0 {
            return StageLatencySnapshot::default();
        }
        let mut buf = [0u64; RING_CAPACITY];
        let slice = &mut buf[..self.len];
        slice.copy_from_slice(&self.samples[..self.len]);
        slice.sort_unstable();
        StageLatencySnapshot {
            count: self.count,
            p50_us: percentile_sorted(slice, 50),
            p95_us: percentile_sorted(slice, 95),
            p99_us: percentile_sorted(slice, 99),
            max_us: self.max_us,
        }
    }
}

#[inline]
fn percentile_sorted(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * pct).div_ceil(100);
    sorted[idx.min(sorted.len() - 1)]
}

/// Wire-ready rolling percentile readout for a single pipeline stage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageLatencySnapshot {
    pub count: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// Complete point-in-time readout of the Blitzkrieg Fast-Path Pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FastPathSnapshot {
    pub book_ingest: StageLatencySnapshot,
    pub spot_ingest: StageLatencySnapshot,
    pub core_lock_wait: StageLatencySnapshot,
    pub eval_cycle: StageLatencySnapshot,
    pub exit_check: StageLatencySnapshot,
    pub order_queue_wait: StageLatencySnapshot,
    pub venue_ack_rtt: StageLatencySnapshot,
    pub stale_books_dropped: u64,
    pub stale_spots_dropped: u64,
    pub read_cache_hits: u64,
    pub read_cache_misses: u64,
}

/// Named hot-path stage for RAII timing guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineStage {
    BookIngest,
    SpotIngest,
    CoreLockWait,
    EvalCycle,
    ExitCheck,
    OrderQueueWait,
    VenueAckRtt,
}

/// Shared, thread-safe Fast-Path Pipeline telemetry collector.
#[derive(Debug, Default)]
pub struct FastPathTelemetry {
    book_ingest: Mutex<LatencyRing>,
    spot_ingest: Mutex<LatencyRing>,
    core_lock_wait: Mutex<LatencyRing>,
    eval_cycle: Mutex<LatencyRing>,
    exit_check: Mutex<LatencyRing>,
    order_queue_wait: Mutex<LatencyRing>,
    venue_ack_rtt: Mutex<LatencyRing>,
    order_dispatched_at: Mutex<VecDeque<(String, Instant)>>,
    stale_books_dropped: AtomicU64,
    stale_spots_dropped: AtomicU64,
    read_cache_hits: AtomicU64,
    read_cache_misses: AtomicU64,
}

/// RAII scope guard that records elapsed microseconds on drop.
pub struct StageTimer<'a> {
    telemetry: &'a FastPathTelemetry,
    stage: PipelineStage,
    started: Instant,
}

impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        let elapsed_us = self.started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.telemetry.record_us(self.stage, elapsed_us);
    }
}

/// Owned RAII scope guard for `&mut self` methods that cannot keep an immutable
/// borrow of `self.fastpath` alive across the body.
pub struct OwnedStageTimer {
    telemetry: Arc<FastPathTelemetry>,
    stage: PipelineStage,
    started: Instant,
}

impl Drop for OwnedStageTimer {
    fn drop(&mut self) {
        let elapsed_us = self.started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.telemetry.record_us(self.stage, elapsed_us);
    }
}

impl FastPathTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn start(&self, stage: PipelineStage) -> StageTimer<'_> {
        StageTimer {
            telemetry: self,
            stage,
            started: Instant::now(),
        }
    }

    #[inline]
    pub fn start_owned(self: &Arc<Self>, stage: PipelineStage) -> OwnedStageTimer {
        OwnedStageTimer {
            telemetry: Arc::clone(self),
            stage,
            started: Instant::now(),
        }
    }

    #[inline]
    pub fn record_us(&self, stage: PipelineStage, value_us: u64) {
        let ring = match stage {
            PipelineStage::BookIngest => &self.book_ingest,
            PipelineStage::SpotIngest => &self.spot_ingest,
            PipelineStage::CoreLockWait => &self.core_lock_wait,
            PipelineStage::EvalCycle => &self.eval_cycle,
            PipelineStage::ExitCheck => &self.exit_check,
            PipelineStage::OrderQueueWait => &self.order_queue_wait,
            PipelineStage::VenueAckRtt => &self.venue_ack_rtt,
        };
        let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
        guard.record(value_us);
    }

    #[inline]
    pub fn record_since(&self, stage: PipelineStage, started: Instant) {
        let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.record_us(stage, elapsed_us);
    }

    /// Stamp monotonic egress dispatch time for `core_order_id` and record
    /// admission-to-drain queue wait when `created_at_ms` is valid.
    pub fn note_order_dispatched(&self, core_order_id: &str, created_at_ms: i64, now_ms: i64) {
        if created_at_ms > 0 && now_ms >= created_at_ms {
            let wait_us = now_ms.saturating_sub(created_at_ms).saturating_mul(1_000) as u64;
            self.record_us(PipelineStage::OrderQueueWait, wait_us);
        }
        let now = Instant::now();
        let mut guard = self
            .order_dispatched_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, ts)) = guard.iter_mut().find(|(id, _)| id == core_order_id) {
            *ts = now;
            return;
        }
        if guard.len() >= IN_FLIGHT_DISPATCH_CAP {
            guard.pop_front();
        }
        guard.push_back((core_order_id.to_string(), now));
    }

    /// Complete the monotonic dispatch-to-ack/reject RTT timer for `core_order_id`.
    pub fn note_order_ack(&self, core_order_id: &str) {
        let started = {
            let mut guard = self
                .order_dispatched_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .position(|(id, _)| id == core_order_id)
                .and_then(|idx| guard.remove(idx))
                .map(|(_, ts)| ts)
        };
        if let Some(started) = started {
            self.record_since(PipelineStage::VenueAckRtt, started);
        }
    }

    #[inline]
    pub fn inc_stale_books_dropped(&self) {
        self.stale_books_dropped.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_stale_spots_dropped(&self) {
        self.stale_spots_dropped.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_read_cache_hit(&self) {
        self.read_cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_read_cache_miss(&self) {
        self.read_cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Materialize a consistent, wire-serializable snapshot of all pipeline stages.
    pub fn snapshot(&self) -> FastPathSnapshot {
        FastPathSnapshot {
            book_ingest: self
                .book_ingest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            spot_ingest: self
                .spot_ingest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            core_lock_wait: self
                .core_lock_wait
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            eval_cycle: self
                .eval_cycle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            exit_check: self
                .exit_check
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            order_queue_wait: self
                .order_queue_wait
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            venue_ack_rtt: self
                .venue_ack_rtt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
            stale_books_dropped: self.stale_books_dropped.load(Ordering::Relaxed),
            stale_spots_dropped: self.stale_spots_dropped.load(Ordering::Relaxed),
            read_cache_hits: self.read_cache_hits.load(Ordering::Relaxed),
            read_cache_misses: self.read_cache_misses.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_computes_exact_percentiles_and_wraps_bounded() {
        let tel = FastPathTelemetry::new();
        for v in 1..=100u64 {
            tel.record_us(PipelineStage::EvalCycle, v * 10);
        }
        let snap = tel.snapshot();
        assert_eq!(snap.eval_cycle.count, 100);
        assert_eq!(snap.eval_cycle.p50_us, 510);
        assert_eq!(snap.eval_cycle.p95_us, 960);
        assert_eq!(snap.eval_cycle.p99_us, 1000);
        assert_eq!(snap.eval_cycle.max_us, 1000);

        // Push 300 smaller samples past RING_CAPACITY so rolling p50/p99 reflect
        // the fresh window while `count` and lifetime `max_us` stay monotonic.
        for _ in 0..300 {
            tel.record_us(PipelineStage::EvalCycle, 50);
        }
        let wrapped = tel.snapshot();
        assert_eq!(wrapped.eval_cycle.count, 400);
        assert_eq!(wrapped.eval_cycle.p50_us, 50);
        assert_eq!(wrapped.eval_cycle.p99_us, 50);
        assert_eq!(wrapped.eval_cycle.max_us, 1000);
    }

    #[test]
    fn dispatch_and_ack_track_queue_wait_and_rtt_with_bounded_map() {
        let tel = FastPathTelemetry::new();
        for i in 0..300usize {
            tel.note_order_dispatched(&format!("ord-{i}"), 1_000, 1_012);
        }
        // Only the newest IN_FLIGHT_DISPATCH_CAP entries stay tracked.
        tel.note_order_ack("ord-0");
        assert_eq!(tel.snapshot().venue_ack_rtt.count, 0);

        tel.note_order_ack("ord-299");
        let snap = tel.snapshot();
        assert_eq!(snap.order_queue_wait.count, 300);
        assert_eq!(snap.order_queue_wait.p50_us, 12_000);
        assert_eq!(snap.venue_ack_rtt.count, 1);
    }

    #[test]
    fn stage_timer_and_atomic_counters_serialize_cleanly() {
        let tel = FastPathTelemetry::new();
        {
            let _guard = tel.start(PipelineStage::ExitCheck);
        }
        tel.inc_stale_books_dropped();
        tel.inc_stale_spots_dropped();
        tel.inc_read_cache_hit();
        tel.inc_read_cache_hit();
        tel.inc_read_cache_miss();

        let snap = tel.snapshot();
        assert_eq!(snap.exit_check.count, 1);
        assert_eq!(snap.stale_books_dropped, 1);
        assert_eq!(snap.stale_spots_dropped, 1);
        assert_eq!(snap.read_cache_hits, 2);
        assert_eq!(snap.read_cache_misses, 1);

        let json = serde_json::to_value(&snap).expect("snapshot must serialize");
        assert_eq!(json["exitCheck"]["count"], 1);
        assert_eq!(json["readCacheHits"], 2);
        assert_eq!(json["readCacheMisses"], 1);
    }
}
