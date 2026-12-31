//! Zero-allocation opt-in stage profiler for `EventBacktester`.
//!
//! Disabled by default: when `EventBacktester::with_profile(false)` (the default),
//! no `Instant::now()` calls run and `BacktestReport::profile` stays `None`
//! (omitted from serialized JSON so default reports remain byte-identical).
//!
//! When enabled (`--backtest-profile`), each stage records nanosecond samples into
//! a fixed-size log-linear histogram (64 exact 1-ns bins + 16 linear sub-bins
//! per octave covering `64ns .. ~73s`, < 3.2% max relative error, zero heap
//! allocation per sample) and merges cleanly across parallel worker threads.

use serde::Serialize;
use std::fmt::Write as _;
use std::time::Instant;

const EXACT_BINS: usize = 64;
const SUB_BITS: usize = 4; // 16 linear sub-buckets per power-of-two octave
const SUB_BINS: usize = 1 << SUB_BITS;
const NUM_OCTAVES: usize = 30; // covers 2^6 .. 2^36 ns (~68.7 s)
const TOTAL_BINS: usize = EXACT_BINS + NUM_OCTAVES * SUB_BINS;

/// Fixed-size log-linear latency histogram with exact min/max/sum tracking.
#[derive(Debug, Clone)]
pub struct StageHistogram {
    bins: [u64; TOTAL_BINS],
    pub count: u64,
    pub total_ns: u64,
    pub min_ns: u64,
    pub max_ns: u64,
}

impl Default for StageHistogram {
    fn default() -> Self {
        Self {
            bins: [0u64; TOTAL_BINS],
            count: 0,
            total_ns: 0,
            min_ns: u64::MAX,
            max_ns: 0,
        }
    }
}

impl StageHistogram {
    #[inline]
    pub fn record_ns(&mut self, ns: u64) {
        let idx = bin_index(ns);
        self.bins[idx] = self.bins[idx].saturating_add(1);
        self.count = self.count.saturating_add(1);
        self.total_ns = self.total_ns.saturating_add(ns);
        if ns < self.min_ns {
            self.min_ns = ns;
        }
        if ns > self.max_ns {
            self.max_ns = ns;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        for (dst, src) in self.bins.iter_mut().zip(other.bins.iter()) {
            *dst = dst.saturating_add(*src);
        }
        self.count = self.count.saturating_add(other.count);
        self.total_ns = self.total_ns.saturating_add(other.total_ns);
        if other.min_ns < self.min_ns {
            self.min_ns = other.min_ns;
        }
        if other.max_ns > self.max_ns {
            self.max_ns = other.max_ns;
        }
    }

    /// Approximate percentile in nanoseconds (clamped to `[min_ns, max_ns]`).
    pub fn percentile_ns(&self, q_per_10000: u64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let target = ((self.count - 1).saturating_mul(q_per_10000)).div_ceil(10_000) + 1;
        let mut seen = 0u64;
        for (idx, &c) in self.bins.iter().enumerate() {
            if c == 0 {
                continue;
            }
            seen = seen.saturating_add(c);
            if seen >= target {
                return bin_midpoint_ns(idx).clamp(self.min_ns, self.max_ns);
            }
        }
        self.max_ns
    }

    pub fn snapshot(&self, denom_ns: u64) -> StageProfileReport {
        if self.count == 0 {
            return StageProfileReport::default();
        }
        let total_ms = self.total_ns as f64 / 1_000_000.0;
        let share_pct = if denom_ns == 0 {
            0.0
        } else {
            (self.total_ns as f64 * 100.0) / denom_ns as f64
        };
        let mean_us = (self.total_ns as f64 / self.count as f64) / 1_000.0;
        StageProfileReport {
            count: self.count,
            total_ms,
            share_pct,
            mean_us,
            p50_us: self.percentile_ns(5_000) as f64 / 1_000.0,
            p90_us: self.percentile_ns(9_000) as f64 / 1_000.0,
            p99_us: self.percentile_ns(9_900) as f64 / 1_000.0,
            p99_9_us: self.percentile_ns(9_990) as f64 / 1_000.0,
            max_us: self.max_ns as f64 / 1_000.0,
        }
    }
}

#[inline]
fn bin_index(ns: u64) -> usize {
    if ns < EXACT_BINS as u64 {
        return ns as usize;
    }
    let msb = 63 - ns.leading_zeros() as usize; // >= 6
    let octave = msb - 6;
    if octave >= NUM_OCTAVES {
        return TOTAL_BINS - 1;
    }
    let shift = msb - SUB_BITS;
    let sub = ((ns >> shift) as usize) & (SUB_BINS - 1);
    EXACT_BINS + octave * SUB_BINS + sub
}

#[inline]
fn bin_midpoint_ns(idx: usize) -> u64 {
    if idx < EXACT_BINS {
        return idx as u64;
    }
    let rel = idx - EXACT_BINS;
    let octave = rel / SUB_BINS;
    let sub = rel % SUB_BINS;
    let msb = octave + 6;
    let shift = msb - SUB_BITS;
    let lo = (1u64 << msb) | ((sub as u64) << shift);
    let step = 1u64 << shift;
    lo.saturating_add(step / 2)
}

/// Summary statistics for a single backtest stage.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageProfileReport {
    pub count: u64,
    pub total_ms: f64,
    pub share_pct: f64,
    pub mean_us: f64,
    pub p50_us: f64,
    pub p90_us: f64,
    pub p99_us: f64,
    pub p99_9_us: f64,
    pub max_us: f64,
}

/// Complete 8-stage backtest profile breakdown (wall time + per-stage quantiles).
///
/// `sum_worker_wall_ms` sums each worker's wall-clock elapsed duration
/// (including I/O or lock waits), and `parallel_efficiency_pct` reports worker
/// wall-time concurrency overlap rather than OS CPU utilization.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BacktestProfileReport {
    pub wall_ms: f64,
    pub events: u64,
    pub events_per_sec: f64,
    pub workers: usize,
    pub parallel_mode: String,
    pub sum_worker_wall_ms: f64,
    pub effective_speedup: f64,
    pub parallel_efficiency_pct: f64,
    pub io_parse: StageProfileReport,
    pub book_rebuild: StageProfileReport,
    pub tick_ctx_marshal: StageProfileReport,
    pub lua_evaluate: StageProfileReport,
    pub output_convert: StageProfileReport,
    pub sim_match_risk_exits: StageProfileReport,
    pub ledger_events_drain: StageProfileReport,
    pub unattributed_ms: f64,
    pub lua_on_book_calls: u64,
    pub lua_on_book_ms: f64,
}

impl BacktestProfileReport {
    pub fn render_table(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "  profile          : wall {:.2} ms | {:.0} ev/s | workers {} ({}) | sum-wall {:.2} ms | speedup {:.2}x ({:.1}% eff)",
            self.wall_ms,
            self.events_per_sec,
            self.workers,
            self.parallel_mode,
            self.sum_worker_wall_ms,
            self.effective_speedup,
            self.parallel_efficiency_pct,
        );
        let _ = writeln!(
            s,
            "    {:<22} {:>10} {:>10} {:>7} {:>9} {:>9} {:>9} {:>10} {:>10}",
            "stage",
            "count",
            "total_ms",
            "share%",
            "p50_us",
            "p90_us",
            "p99_us",
            "p99.9_us",
            "max_us"
        );
        let rows = [
            ("L2 IO/parse", &self.io_parse),
            ("Book rebuild", &self.book_rebuild),
            ("TickCtx/Rust->Lua", &self.tick_ctx_marshal),
            ("Lua evaluate", &self.lua_evaluate),
            ("StrategyOutput conv", &self.output_convert),
            ("Sim match/risk/exit", &self.sim_match_risk_exits),
            ("Ledger/events/drain", &self.ledger_events_drain),
        ];
        for (label, r) in rows {
            let _ = writeln!(
                s,
                "    {:<22} {:>10} {:>10.2} {:>6.1}% {:>9.2} {:>9.2} {:>9.2} {:>10.2} {:>10.2}",
                label,
                r.count,
                r.total_ms,
                r.share_pct,
                r.p50_us,
                r.p90_us,
                r.p99_us,
                r.p99_9_us,
                r.max_us
            );
        }
        let _ = writeln!(
            s,
            "    (sub-breakdown: lua on_book calls={}, on_book_ms={:.2}; unattributed_ms={:.2})",
            self.lua_on_book_calls, self.lua_on_book_ms, self.unattributed_ms
        );
        s
    }
}

/// Live collector owned by one `EventBacktester` when profiling is enabled.
#[derive(Debug, Clone)]
pub struct BacktestProfiler {
    pub wall_start: Instant,
    pub io_parse: StageHistogram,
    pub book_rebuild: StageHistogram,
    pub tick_ctx_marshal: StageHistogram,
    pub lua_evaluate: StageHistogram,
    pub output_convert: StageHistogram,
    pub sim_match_risk_exits: StageHistogram,
    pub ledger_events_drain: StageHistogram,
    pub lua_on_book_calls: u64,
    pub lua_on_book_ns: u64,
}

impl Default for BacktestProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl BacktestProfiler {
    pub fn new() -> Self {
        Self {
            wall_start: Instant::now(),
            io_parse: StageHistogram::default(),
            book_rebuild: StageHistogram::default(),
            tick_ctx_marshal: StageHistogram::default(),
            lua_evaluate: StageHistogram::default(),
            output_convert: StageHistogram::default(),
            sim_match_risk_exits: StageHistogram::default(),
            ledger_events_drain: StageHistogram::default(),
            lua_on_book_calls: 0,
            lua_on_book_ns: 0,
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.io_parse.merge(&other.io_parse);
        self.book_rebuild.merge(&other.book_rebuild);
        self.tick_ctx_marshal.merge(&other.tick_ctx_marshal);
        self.lua_evaluate.merge(&other.lua_evaluate);
        self.output_convert.merge(&other.output_convert);
        self.sim_match_risk_exits.merge(&other.sim_match_risk_exits);
        self.ledger_events_drain.merge(&other.ledger_events_drain);
        self.lua_on_book_calls = self
            .lua_on_book_calls
            .saturating_add(other.lua_on_book_calls);
        self.lua_on_book_ns = self.lua_on_book_ns.saturating_add(other.lua_on_book_ns);
    }

    /// Finalize into a report. For parallel runs pass the outer wall duration
    /// and sum of worker wall durations.
    pub fn finalize(
        &self,
        events: u64,
        workers: usize,
        parallel_mode: &str,
    ) -> BacktestProfileReport {
        let wall_ns = self.wall_start.elapsed().as_nanos() as u64;
        self.finalize_with_wall(events, wall_ns, wall_ns, workers, parallel_mode)
    }

    pub fn finalize_with_wall(
        &self,
        events: u64,
        wall_ns: u64,
        sum_worker_wall_ns: u64,
        workers: usize,
        parallel_mode: &str,
    ) -> BacktestProfileReport {
        let accounted_ns = self
            .io_parse
            .total_ns
            .saturating_add(self.book_rebuild.total_ns)
            .saturating_add(self.tick_ctx_marshal.total_ns)
            .saturating_add(self.lua_evaluate.total_ns)
            .saturating_add(self.output_convert.total_ns)
            .saturating_add(self.sim_match_risk_exits.total_ns)
            .saturating_add(self.ledger_events_drain.total_ns);
        let denom_ns = accounted_ns.max(sum_worker_wall_ns).max(1);
        let wall_ms = wall_ns as f64 / 1_000_000.0;
        let sum_worker_wall_ms = sum_worker_wall_ns as f64 / 1_000_000.0;
        let events_per_sec = if wall_ns == 0 {
            0.0
        } else {
            events as f64 / (wall_ns as f64 / 1_000_000_000.0)
        };
        let effective_speedup = if wall_ns == 0 {
            1.0
        } else {
            sum_worker_wall_ns as f64 / wall_ns as f64
        };
        let parallel_efficiency_pct = if workers == 0 {
            0.0
        } else {
            (effective_speedup * 100.0) / workers as f64
        };
        BacktestProfileReport {
            wall_ms,
            events,
            events_per_sec,
            workers: workers.max(1),
            parallel_mode: parallel_mode.to_string(),
            sum_worker_wall_ms,
            effective_speedup,
            parallel_efficiency_pct,
            io_parse: self.io_parse.snapshot(denom_ns),
            book_rebuild: self.book_rebuild.snapshot(denom_ns),
            tick_ctx_marshal: self.tick_ctx_marshal.snapshot(denom_ns),
            lua_evaluate: self.lua_evaluate.snapshot(denom_ns),
            output_convert: self.output_convert.snapshot(denom_ns),
            sim_match_risk_exits: self.sim_match_risk_exits.snapshot(denom_ns),
            ledger_events_drain: self.ledger_events_drain.snapshot(denom_ns),
            unattributed_ms: sum_worker_wall_ns.saturating_sub(accounted_ns) as f64 / 1_000_000.0,
            lua_on_book_calls: self.lua_on_book_calls,
            lua_on_book_ms: self.lua_on_book_ns as f64 / 1_000_000.0,
        }
    }
}
