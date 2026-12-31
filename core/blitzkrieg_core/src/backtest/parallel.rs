//! Native parallel backtest engine across independent workers.
//!
//! Every worker thread owns an isolated `EventBacktester`, `Core`,
//! `SimulatedExchange` (`SimState`), `AccountLedger`, `RiskGate`, and Lua VM.
//! Zero shared mutable trading state exists between workers; parallelism uses
//! `std::thread::scope` with an atomic work-stealing cursor (zero extra crates).
//!
//! Supported axes:
//! * `run_parallel_time_segments`: round-boundary seek-sliced archive replay
//!   with warmup prefixes and exact half-open trade-entry ownership deduplication.
//! * `run_parallel_strategies`: isolated per-strategy runs (byte-identical
//!   `tradesSha256` per strategy vs serial).
//! * `run_parallel_assets`: isolated per-asset runs (byte-identical
//!   `tradesSha256` per asset vs serial).
//! * `run_parallel_param_grid`: Cartesian product parameter sweeps
//!   (byte-identical `tradesSha256` per cell vs serial).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::data_source::{
    DataSource, SourceStats, TimedEvent, event_at_ms, event_from_json, resolve_segment_paths,
};
use crate::engine::DataEvent;
use crate::service::CoreConfig;

use super::driver::EventBacktester;
use super::profile::BacktestProfiler;
use super::shared_source::SharedEventBuffer;
use super::types::{
    BacktestConfig, BacktestReport, Backtester, CashflowReport, FillStats, OrderCounts, TradeLine,
    TradeStats, json_decimal,
};

/// One parameter-sweep axis (`strategy:knob=v1,v2,...`).
#[derive(Debug, Clone)]
pub struct SweepAxis {
    pub strategy: String,
    pub knob: String,
    pub values: Vec<String>,
}

/// One cell of a parallel matrix run (strategy / asset / parameter grid).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelEntryReport {
    pub label: String,
    pub wall_ms: f64,
    pub report: BacktestReport,
}

/// Aggregated report for parallel strategies, assets, or parameter sweeps.
///
/// `sum_worker_wall_ms` is the sum of per-worker wall-clock durations (including
/// I/O, lock waits, or sleep), and `parallel_efficiency_pct` measures worker
/// wall-time concurrency overlap rather than OS CPU utilization.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelMatrixReport {
    pub axis: String,
    pub workers: usize,
    pub wall_ms: f64,
    pub sum_worker_wall_ms: f64,
    pub effective_speedup: f64,
    pub parallel_efficiency_pct: f64,
    pub entries: Vec<ParallelEntryReport>,
}

impl ParallelMatrixReport {
    pub fn render_table(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "parallel backtest [{}] — {} run(s), {} worker(s), wall {:.2} ms, sum-wall {:.2} ms, speedup {:.2}x ({:.1}% eff)",
            self.axis,
            self.entries.len(),
            self.workers,
            self.wall_ms,
            self.sum_worker_wall_ms,
            self.effective_speedup,
            self.parallel_efficiency_pct
        );
        let _ = writeln!(
            s,
            "  {:<36} {:>7} {:>8} {:>9} {:>10} {:>10} {:>9}  sha256[:12]",
            "label", "closed", "wr%", "pf", "net$", "mdd$", "wall_ms"
        );
        for e in &self.entries {
            let t = &e.report.trades;
            let pf = t
                .profit_factor
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "n/a".into());
            let sha = &e.report.trades_sha256[..e.report.trades_sha256.len().min(12)];
            let _ = writeln!(
                s,
                "  {:<36} {:>7} {:>7.2}% {:>9} {:>10.2} {:>10.2} {:>9.1}  {}",
                e.label,
                t.closed,
                t.win_rate_pct,
                pf,
                t.net_pnl_usd,
                t.max_drawdown_usd,
                e.wall_ms,
                sha
            );
        }
        s
    }
}

/// Run `tasks` across up to `jobs` scoped OS threads using atomic work-stealing.
/// Results are returned in the exact input order of `tasks`, along with
/// `(outer_wall_ns, sum_worker_wall_ns)` where `sum_worker_wall_ns` sums each
/// task's elapsed wall-clock duration.
pub fn run_jobs_parallel<T, R, F>(jobs: usize, tasks: Vec<T>, worker_fn: F) -> (Vec<R>, u64, u64)
where
    T: Send + Sync,
    R: Send,
    F: Fn(usize, &T) -> R + Sync,
{
    let n = tasks.len();
    if n == 0 {
        return (Vec::new(), 0, 0);
    }
    let workers = jobs.clamp(1, n);
    let wall_start = Instant::now();
    if workers <= 1 {
        let mut out = Vec::with_capacity(n);
        let mut sum_ns = 0u64;
        for (i, t) in tasks.iter().enumerate() {
            let t0 = Instant::now();
            let r = worker_fn(i, t);
            sum_ns = sum_ns.saturating_add(t0.elapsed().as_nanos() as u64);
            out.push(r);
        }
        let wall_ns = wall_start.elapsed().as_nanos() as u64;
        return (out, wall_ns, sum_ns);
    }

    let cursor = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, R, u64)>> = Mutex::new(Vec::with_capacity(n));
    let worker_fn_ref = &worker_fn;
    let tasks_ref = &tasks;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let cursor_ref = &cursor;
            let results_ref = &results;
            scope.spawn(move || {
                loop {
                    let idx = cursor_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= n {
                        break;
                    }
                    let t0 = Instant::now();
                    let r = worker_fn_ref(idx, &tasks_ref[idx]);
                    let elapsed = t0.elapsed().as_nanos() as u64;
                    if let Ok(mut guard) = results_ref.lock() {
                        guard.push((idx, r, elapsed));
                    }
                }
            });
        }
    });

    let wall_ns = wall_start.elapsed().as_nanos() as u64;
    let mut collected = results.into_inner().unwrap_or_default();
    collected.sort_by_key(|(idx, _, _)| *idx);
    let sum_ns = collected
        .iter()
        .fold(0u64, |acc, (_, _, ns)| acc.saturating_add(*ns));
    let out = collected.into_iter().map(|(_, r, _)| r).collect();
    (out, wall_ns, sum_ns)
}

/// Byte-offset anchor for a round-market boundary inside an archive segment.
#[derive(Debug, Clone, Copy)]
struct RoundMarker {
    file_idx: usize,
    byte_offset: u64,
    at_ms: i64,
}

/// Lightweight index of an archive (or rotated segment family) built with a
/// single streaming scan — no full JSON DOM allocation.
#[derive(Debug, Clone)]
pub struct ArchiveIndex {
    pub segment_paths: Vec<PathBuf>,
    markers: Vec<RoundMarker>,
    pub first_at_ms: i64,
    pub last_at_ms: i64,
}

/// Planned round-aligned replay window executed by one isolated worker.
#[derive(Debug, Clone)]
pub struct TimeSegmentPlan {
    pub index: usize,
    pub warmup_start_ms: i64,
    pub own_start_ms: i64,
    pub own_end_ms: i64,
    pub start_file_idx: usize,
    pub start_byte_offset: u64,
    pub is_last: bool,
}

impl ArchiveIndex {
    /// Scan all segments resolved from `archive_path` in write order.
    pub fn scan(archive_path: &Path) -> Result<Self, String> {
        let segment_paths = resolve_segment_paths(archive_path)?;
        if segment_paths
            .iter()
            .any(|p| crate::data_source::is_bkbin_file(p))
        {
            return Err(
                "ArchiveIndex::scan only indexes JSONL files; use SharedEventBuffer or serial replay for >512 MiB .bkbin archives"
                    .to_string(),
            );
        }
        let mut markers = Vec::new();
        let mut first_at_ms = 0i64;
        let mut last_at_ms = 0i64;
        let mut line = String::with_capacity(1024);

        for (file_idx, path) in segment_paths.iter().enumerate() {
            let file = File::open(path)
                .map_err(|e| format!("cannot open segment {}: {e}", path.display()))?;
            let mut reader = BufReader::with_capacity(256 * 1024, file);
            let mut offset = 0u64;
            loop {
                line.clear();
                let n = reader
                    .read_line(&mut line)
                    .map_err(|e| format!("read error in {}: {e}", path.display()))?;
                if n == 0 {
                    break;
                }
                if let Some(at) = extract_at_ms(&line) {
                    if first_at_ms == 0 || at < first_at_ms {
                        first_at_ms = at;
                    }
                    if at > last_at_ms {
                        last_at_ms = at;
                    }
                    if is_round_line(&line) {
                        markers.push(RoundMarker {
                            file_idx,
                            byte_offset: offset,
                            at_ms: at,
                        });
                    }
                }
                offset += n as u64;
            }
        }

        // Collapse bursts of multiple `round` lines within the same second.
        let mut deduped: Vec<RoundMarker> = Vec::with_capacity(markers.len());
        for m in markers {
            if let Some(prev) = deduped.last()
                && m.at_ms.saturating_sub(prev.at_ms) < 5_000
            {
                continue;
            }
            deduped.push(m);
        }

        Ok(Self {
            segment_paths,
            markers: deduped,
            first_at_ms,
            last_at_ms,
        })
    }

    pub fn round_count(&self) -> usize {
        self.markers.len()
    }

    /// Partition indexed round boundaries into up to `segments` balanced plans
    /// with at least `warmup_ms` of history before each segment's owned window.
    pub fn plan_segments(&self, segments: usize, warmup_ms: i64) -> Vec<TimeSegmentPlan> {
        let m = self.markers.len();
        if m == 0 || segments <= 1 {
            return Vec::new();
        }
        let target = segments.min(m);
        if target <= 1 {
            return Vec::new();
        }
        let mut plans = Vec::with_capacity(target);
        for s in 0..target {
            let own_idx = (s * m) / target;
            let end_idx = ((s + 1) * m) / target;
            let own_start_ms = if s == 0 {
                self.first_at_ms
            } else {
                self.markers[own_idx].at_ms
            };
            let is_last = s + 1 == target;
            let own_end_ms = if is_last {
                self.last_at_ms
            } else {
                self.markers[end_idx].at_ms
            };
            let (warmup_start_ms, start_file_idx, start_byte_offset) = if s == 0 {
                (self.first_at_ms, 0, 0)
            } else {
                let target_warm = own_start_ms.saturating_sub(warmup_ms.max(0));
                let mut w_idx = own_idx;
                while w_idx > 0 && self.markers[w_idx].at_ms > target_warm {
                    w_idx -= 1;
                }
                let wm = self.markers[w_idx];
                (wm.at_ms, wm.file_idx, wm.byte_offset)
            };
            plans.push(TimeSegmentPlan {
                index: s,
                warmup_start_ms,
                own_start_ms,
                own_end_ms,
                start_file_idx,
                start_byte_offset,
                is_last,
            });
        }
        plans
    }
}

/// Fast field scan for `"at":<digits>` without constructing a JSON DOM tree.
fn extract_at_ms(line: &str) -> Option<i64> {
    let idx = line.find("\"at\":")?;
    let rest = line[idx + 5..].trim_start();
    let end = rest
        .bytes()
        .position(|b| !b.is_ascii_digit() && b != b'-')
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest[..end].parse::<i64>().ok()
}

fn is_round_line(line: &str) -> bool {
    line.contains("\"k\":\"round\"") || line.contains("\"k\": \"round\"")
}

/// Seek-based `DataSource` reading a slice of an archive's segment list directly
/// from disk without creating temporary shard files.
pub struct SlicedArchiveSource {
    segment_paths: Vec<PathBuf>,
    current_idx: usize,
    reader: Option<BufReader<File>>,
    start_byte_offset: u64,
    stop_after_ms: Option<i64>,
    buf: String,
    events: u64,
    skipped: u64,
    out_of_order: u64,
    spots: u64,
    last_at_ms: Option<i64>,
    label: String,
}

impl SlicedArchiveSource {
    pub fn open(
        segment_paths: Vec<PathBuf>,
        start_file_idx: usize,
        start_byte_offset: u64,
        stop_after_ms: Option<i64>,
        label: String,
    ) -> Result<Self, String> {
        let mut src = Self {
            segment_paths,
            current_idx: start_file_idx,
            reader: None,
            start_byte_offset,
            stop_after_ms,
            buf: String::with_capacity(1024),
            events: 0,
            skipped: 0,
            out_of_order: 0,
            spots: 0,
            last_at_ms: None,
            label,
        };
        src.open_current()?;
        Ok(src)
    }

    fn open_current(&mut self) -> Result<bool, String> {
        let Some(path) = self.segment_paths.get(self.current_idx) else {
            self.reader = None;
            return Ok(false);
        };
        let mut file =
            File::open(path).map_err(|e| format!("cannot open segment {}: {e}", path.display()))?;
        if self.start_byte_offset > 0 {
            file.seek(SeekFrom::Start(self.start_byte_offset))
                .map_err(|e| format!("cannot seek segment {}: {e}", path.display()))?;
            self.start_byte_offset = 0;
        }
        self.reader = Some(BufReader::with_capacity(256 * 1024, file));
        Ok(true)
    }
}

impl DataSource for SlicedArchiveSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        loop {
            let reader = self.reader.as_mut()?;
            self.buf.clear();
            match reader.read_line(&mut self.buf) {
                Ok(0) => {
                    self.current_idx += 1;
                    if !self.open_current().ok()? {
                        return None;
                    }
                    continue;
                }
                Ok(_) => {}
                Err(_) => return None,
            }
            let line = self.buf.trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            let event = match event_from_json(&value) {
                Ok(ev) => ev,
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            let at_ms = event_at_ms(&event);
            if let Some(limit) = self.stop_after_ms
                && at_ms > limit
            {
                return None;
            }
            if matches!(event, DataEvent::Spot { .. }) {
                self.spots += 1;
            }
            if let Some(prev) = self.last_at_ms
                && at_ms < prev
            {
                self.out_of_order += 1;
            }
            self.last_at_ms = Some(at_ms.max(self.last_at_ms.unwrap_or(at_ms)));
            self.events += 1;
            return Some(TimedEvent { at_ms, event });
        }
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    fn stats(&self) -> SourceStats {
        SourceStats {
            events: self.events,
            malformed_lines: self.skipped,
            out_of_order_events: self.out_of_order,
            spot_events: self.spots,
        }
    }
}

/// Compute canonical SHA-256 digest of closed trades in exact report order.
pub fn compute_trades_sha256(trades: &[TradeLine]) -> String {
    let mut hasher = Sha256::new();
    for t in trades {
        let line = serde_json::to_string(t).unwrap_or_default();
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    let mut out = String::with_capacity(64);
    for b in hasher.finalize() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Parallel Dimension 1: split an archive at round boundaries, replay each
/// segment in an isolated `EventBacktester` with a warmup prefix, and merge
/// owned closed trades `[own_start_ms, own_end_ms)` deterministically.
///
/// Falls back cleanly to a single serial replay when `jobs <= 1` or the archive
/// contains fewer than 2 distinct round boundaries.
#[derive(Debug, Clone, Copy)]
struct SegmentOwnershipWindow {
    own_start_ms: i64,
    own_end_ms: i64,
    is_last: bool,
}

/// Filters `DataEvent::Cashflow` events to a segment's owned half-open window
/// `[own_start_ms, own_end_ms)` (inclusive end for the last segment) so wallet
/// rebates and rewards are credited and counted by exactly one worker across
/// overlapping warmup prefixes and settlement tails.
struct CashflowOwnershipSource<S> {
    inner: S,
    own_start_ms: i64,
    own_end_ms: i64,
    is_last: bool,
    dropped_cashflows: u64,
}

impl<S: DataSource> CashflowOwnershipSource<S> {
    fn new(inner: S, own_start_ms: i64, own_end_ms: i64, is_last: bool) -> Self {
        Self {
            inner,
            own_start_ms,
            own_end_ms,
            is_last,
            dropped_cashflows: 0,
        }
    }

    fn owns_cashflow(&self, at_ms: i64) -> bool {
        at_ms >= self.own_start_ms && (self.is_last || at_ms < self.own_end_ms)
    }
}

impl<S: DataSource> DataSource for CashflowOwnershipSource<S> {
    fn next_event(&mut self) -> Option<TimedEvent> {
        loop {
            let te = self.inner.next_event()?;
            if matches!(te.event, DataEvent::Cashflow { .. }) && !self.owns_cashflow(te.at_ms) {
                self.dropped_cashflows += 1;
                continue;
            }
            return Some(te);
        }
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn stats(&self) -> SourceStats {
        let mut s = self.inner.stats();
        s.events = s.events.saturating_sub(self.dropped_cashflows);
        s
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_parallel_time_segments(
    archive: &Path,
    cfg: CoreConfig,
    tick_ms: i64,
    tail_ms: i64,
    warmup_sec: i64,
    knobs: &[(String, String, String)],
    mode: &str,
    auto_route: bool,
    jobs: usize,
    profile_enabled: bool,
) -> Result<BacktestReport, String> {
    let warmup_ms = warmup_sec.max(0).saturating_mul(1000);
    if jobs <= 1 {
        let src = crate::data_source::open_replay_auto(&archive.to_string_lossy())?;
        let mut bt = EventBacktester::new(
            BacktestConfig {
                core: cfg,
                tick_ms,
                tail_ms,
                hot_params: knobs.to_vec(),
                progress: None,
                auto_route,
                mode: mode.to_string(),
            },
            src,
        )
        .with_profile(profile_enabled);
        return bt.run();
    }

    let settle_pad_ms = cfg.default_round_duration_sec.max(60).saturating_mul(1000);
    let base_cfg = &cfg;
    let knobs_shared = knobs;
    let mode_shared = mode;

    // Fast path: decode `.bkbin` or medium `.jsonl` once into shared `Arc<Vec<TimedEvent>>`
    // so all workers read zero-copy slices in RAM (also unlocks time-segment parallelism
    // for binary `.bkbin` archives without JSONL line scanning).
    let (windows, worker_results, wall_ns, sum_worker_wall_ns) = if let Some(shared) =
        SharedEventBuffer::try_load(archive)?
    {
        let shared_plans = shared.plan_time_segments(jobs, warmup_ms);
        if shared_plans.len() <= 1 {
            let mut bt = EventBacktester::new(
                BacktestConfig {
                    core: cfg,
                    tick_ms,
                    tail_ms,
                    hot_params: knobs.to_vec(),
                    progress: None,
                    auto_route,
                    mode: mode.to_string(),
                },
                Box::new(shared.full_source()),
            )
            .with_profile(profile_enabled);
            return bt.run();
        }
        let windows: Vec<SegmentOwnershipWindow> = shared_plans
            .iter()
            .map(|p| SegmentOwnershipWindow {
                own_start_ms: p.own_start_ms,
                own_end_ms: p.own_end_ms,
                is_last: p.is_last,
            })
            .collect();
        let shared_ref = &shared;
        let (res, wall_ns, sum_worker_wall_ns) = run_jobs_parallel(
            jobs,
            shared_plans,
            |_, plan| -> Result<(BacktestReport, Option<BacktestProfiler>), String> {
                let stop_after = if plan.is_last {
                    None
                } else {
                    Some(plan.own_end_ms.saturating_add(settle_pad_ms))
                };
                let label = format!(
                    "slice {} [{}..{})",
                    plan.index, plan.own_start_ms, plan.own_end_ms
                );
                let raw_src = shared_ref.slice(plan.start_idx..shared_ref.len(), stop_after, label);
                let src = CashflowOwnershipSource::new(
                    raw_src,
                    plan.own_start_ms,
                    plan.own_end_ms,
                    plan.is_last,
                );
                let seg_tail = if plan.is_last {
                    tail_ms
                } else {
                    tail_ms.max(settle_pad_ms)
                };
                let mut bt = EventBacktester::new(
                    BacktestConfig {
                        core: base_cfg.clone(),
                        tick_ms,
                        tail_ms: seg_tail,
                        hot_params: knobs_shared.to_vec(),
                        progress: None,
                        auto_route,
                        mode: mode_shared.to_string(),
                    },
                    Box::new(src),
                )
                .with_profile(profile_enabled);
                let report = bt.run()?;
                let prof = bt.take_profiler();
                Ok((report, prof))
            },
        );
        (windows, res, wall_ns, sum_worker_wall_ns)
    } else {
        // Streaming fallback for multi-GB JSONL archives exceeding SHARED_PRELOAD_MAX_BYTES.
        let index = ArchiveIndex::scan(archive)?;
        let plans = index.plan_segments(jobs, warmup_ms);
        if plans.len() <= 1 {
            let src = crate::data_source::open_replay_auto(&archive.to_string_lossy())?;
            let mut bt = EventBacktester::new(
                BacktestConfig {
                    core: cfg,
                    tick_ms,
                    tail_ms,
                    hot_params: knobs.to_vec(),
                    progress: None,
                    auto_route,
                    mode: mode.to_string(),
                },
                src,
            )
            .with_profile(profile_enabled);
            return bt.run();
        }
        let windows: Vec<SegmentOwnershipWindow> = plans
            .iter()
            .map(|p| SegmentOwnershipWindow {
                own_start_ms: p.own_start_ms,
                own_end_ms: p.own_end_ms,
                is_last: p.is_last,
            })
            .collect();
        let paths_shared = &index.segment_paths;
        let (res, wall_ns, sum_worker_wall_ns) = run_jobs_parallel(
            jobs,
            plans,
            |_, plan| -> Result<(BacktestReport, Option<BacktestProfiler>), String> {
                let stop_after = if plan.is_last {
                    None
                } else {
                    Some(plan.own_end_ms.saturating_add(settle_pad_ms))
                };
                let label = format!(
                    "slice {} [{}..{})",
                    plan.index, plan.own_start_ms, plan.own_end_ms
                );
                let raw_src = SlicedArchiveSource::open(
                    paths_shared.clone(),
                    plan.start_file_idx,
                    plan.start_byte_offset,
                    stop_after,
                    label,
                )?;
                let src = CashflowOwnershipSource::new(
                    raw_src,
                    plan.own_start_ms,
                    plan.own_end_ms,
                    plan.is_last,
                );
                let seg_tail = if plan.is_last {
                    tail_ms
                } else {
                    tail_ms.max(settle_pad_ms)
                };
                let mut bt = EventBacktester::new(
                    BacktestConfig {
                        core: base_cfg.clone(),
                        tick_ms,
                        tail_ms: seg_tail,
                        hot_params: knobs_shared.to_vec(),
                        progress: None,
                        auto_route,
                        mode: mode_shared.to_string(),
                    },
                    Box::new(src),
                )
                .with_profile(profile_enabled);
                let report = bt.run()?;
                let prof = bt.take_profiler();
                Ok((report, prof))
            },
        );
        (windows, res, wall_ns, sum_worker_wall_ns)
    };

    let mut owned_trades: Vec<TradeLine> = Vec::new();
    let mut merged_source_stats = SourceStats::default();
    let mut merged_orders = OrderCounts::default();
    let mut merged_fill_stats = FillStats::default();
    let mut merged_fills = 0u64;
    let mut merged_rebate_usd = Decimal::ZERO;
    let mut merged_cashflows = CashflowReport::default();
    let mut merged_open_positions = 0usize;
    let mut merged_open_notional = Decimal::ZERO;
    let mut merged_risk_alerts: Vec<String> = Vec::new();
    let mut merged_errors: Vec<String> = Vec::new();
    let mut strat_acc: BTreeMap<String, (Decimal, u64, u64, Decimal)> = BTreeMap::new();
    let mut merged_profiler = profile_enabled.then(BacktestProfiler::new);
    let mut first_report: Option<BacktestReport> = None;
    let mut last_report: Option<BacktestReport> = None;

    for (plan, res) in windows.iter().zip(worker_results) {
        let (rep, prof) = res?;
        if let (Some(dst), Some(src)) = (&mut merged_profiler, &prof) {
            dst.merge(src);
        }
        // Only trades whose entry falls in `[own_start_ms, own_end_ms)` are
        // owned by this segment; warmup trades are discarded.
        for t in &rep.trade_lines {
            let in_window = t.entry_time_ms >= plan.own_start_ms
                && (plan.is_last || t.entry_time_ms < plan.own_end_ms);
            if in_window {
                owned_trades.push(t.clone());
                let entry = strat_acc.entry(t.strategy.clone()).or_insert((
                    Decimal::ZERO,
                    0,
                    0,
                    Decimal::ZERO,
                ));
                entry.0 += t.net_pnl_usd;
                entry.1 += 1;
            }
        }
        merged_source_stats.events += rep.source_stats.events;
        merged_source_stats.malformed_lines += rep.source_stats.malformed_lines;
        merged_source_stats.out_of_order_events += rep.source_stats.out_of_order_events;
        merged_source_stats.spot_events += rep.source_stats.spot_events;

        merged_orders.orders += rep.orders.orders;
        merged_orders.filled += rep.orders.filled;
        merged_orders.cancelled += rep.orders.cancelled;
        merged_orders.rejected += rep.orders.rejected;
        merged_orders.failed += rep.orders.failed;
        if plan.is_last {
            merged_orders.live_at_end = rep.orders.live_at_end;
            merged_open_positions = rep.open_positions;
            merged_open_notional = rep.open_notional_usd;
        }
        merged_fill_stats.orders += rep.fill_stats.orders;
        merged_fill_stats.filled_orders += rep.fill_stats.filled_orders;
        merged_fill_stats.partial_orders += rep.fill_stats.partial_orders;
        merged_fill_stats.unfilled_orders += rep.fill_stats.unfilled_orders;
        merged_fills += rep.fills;
        merged_rebate_usd += rep.maker_rebate_usd;
        merged_cashflows.rebates += rep.cashflows.rebates;
        merged_cashflows.rebates_usd += rep.cashflows.rebates_usd;
        merged_cashflows.rewards += rep.cashflows.rewards;
        merged_cashflows.rewards_usd += rep.cashflows.rewards_usd;

        for st in &rep.strategies {
            let name = st
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let fees = json_decimal(st.get("feesUsd")).unwrap_or(Decimal::ZERO);
            let open = if plan.is_last {
                st.get("openPositions").and_then(Value::as_u64).unwrap_or(0)
            } else {
                0
            };
            let e = strat_acc
                .entry(name)
                .or_insert((Decimal::ZERO, 0, 0, Decimal::ZERO));
            e.2 = open;
            e.3 += fees;
        }

        if merged_risk_alerts.len() < super::types::MAX_MESSAGES {
            for a in &rep.risk_alerts {
                if merged_risk_alerts.len() >= super::types::MAX_MESSAGES {
                    break;
                }
                merged_risk_alerts.push(a.clone());
            }
        }
        if merged_errors.len() < super::types::MAX_MESSAGES {
            for e in &rep.errors {
                if merged_errors.len() >= super::types::MAX_MESSAGES {
                    break;
                }
                merged_errors.push(e.clone());
            }
        }
        if first_report.is_none() {
            first_report = Some(rep.clone());
        }
        last_report = Some(rep);
    }

    // Deterministic canonical ordering across merged slices.
    owned_trades.sort_by(|a, b| {
        a.exit_time_ms
            .cmp(&b.exit_time_ms)
            .then_with(|| a.entry_time_ms.cmp(&b.entry_time_ms))
            .then_with(|| a.strategy.cmp(&b.strategy))
            .then_with(|| a.token_id.cmp(&b.token_id))
            .then_with(|| a.id.cmp(&b.id))
    });
    let total_fees: Decimal = strat_acc.values().map(|v| v.3).sum();
    let trade_stats =
        TradeStats::of_trades_with_equity(&owned_trades, total_fees, cfg.dry_seed_balance);
    let trades_sha256 = compute_trades_sha256(&owned_trades);

    let total_ord = Decimal::from(merged_fill_stats.orders);
    if total_ord > Decimal::ZERO {
        merged_fill_stats.fill_rate_pct =
            Decimal::from(merged_fill_stats.filled_orders + merged_fill_stats.partial_orders)
                * Decimal::ONE_HUNDRED
                / total_ord;
        merged_fill_stats.partial_rate_pct =
            Decimal::from(merged_fill_stats.partial_orders) * Decimal::ONE_HUNDRED / total_ord;
    }

    let strategies: Vec<Value> = strat_acc
        .into_iter()
        .map(|(name, (pnl, closed, open, fees))| {
            serde_json::json!({
                "name": name,
                "netPnlUsd": pnl.to_string(),
                "closedTrades": closed,
                "openPositions": open,
                "feesUsd": fees.to_string(),
            })
        })
        .collect();

    let first = first_report.ok_or_else(|| "no parallel segment produced a report".to_string())?;
    let last = last_report.unwrap_or_else(|| first.clone());
    let workers = jobs.clamp(1, windows.len());
    let profile_report = merged_profiler.map(|p| {
        p.finalize_with_wall(
            merged_source_stats.events,
            wall_ns,
            sum_worker_wall_ns,
            workers,
            "time_segments",
        )
    });

    Ok(BacktestReport {
        source: format!(
            "{} ({} parallel slices, warmup {}s)",
            archive.display(),
            windows.len(),
            warmup_sec.max(0)
        ),
        source_stats: merged_source_stats,
        tick_ms: first.tick_ms,
        tail_ms,
        start_at_ms: first.start_at_ms,
        end_at_ms: last.end_at_ms,
        virtual_ms: last.end_at_ms.saturating_sub(first.start_at_ms),
        fill_model: first.fill_model,
        mode: mode.to_string(),
        fee_schedule: first.fee_schedule,
        exit_policy: first.exit_policy,
        cashflows: merged_cashflows,
        entry_maker_timeout_ms: first.entry_maker_timeout_ms,
        orders: merged_orders,
        fill_stats: merged_fill_stats,
        fills: merged_fills,
        trades: trade_stats,
        strategies,
        feed: last.feed,
        blocked: last.blocked,
        open_positions: merged_open_positions,
        open_notional_usd: merged_open_notional,
        risk_alerts: merged_risk_alerts,
        errors: merged_errors,
        trade_lines: owned_trades,
        trade_lines_truncated: 0,
        trades_sha256,
        maker_rebate_usd: merged_rebate_usd,
        forced_dry: true,
        profile: profile_report,
    })
}

/// Filters `RoundMarkets` down to a single asset so `--backtest-parallel-by
/// assets` truly isolates tradable markets per worker (preserving all `Spot`
/// rows so cross-asset leader anchors like BTC spot stay intact).
struct AssetFilterSource {
    inner: Box<dyn DataSource>,
    asset: String,
    filtered_events: u64,
}

impl DataSource for AssetFilterSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        let mut te = self.inner.next_event()?;
        if let DataEvent::RoundMarkets { markets, .. } = &mut te.event {
            markets.retain(|m| m.asset.eq_ignore_ascii_case(&self.asset));
        }
        self.filtered_events += 1;
        Some(te)
    }

    fn describe(&self) -> String {
        format!("{} [asset={}]", self.inner.describe(), self.asset)
    }

    fn stats(&self) -> SourceStats {
        self.inner.stats()
    }
}

type KnobOverride = (String, String, String);
type MatrixCell = (String, CoreConfig, Vec<KnobOverride>, Option<String>);

/// Helper to execute a matrix of independent `CoreConfig` + knob cells in parallel.
#[allow(clippy::too_many_arguments)]
fn run_matrix(
    axis: &str,
    archive: &Path,
    jobs: usize,
    tick_ms: i64,
    tail_ms: i64,
    mode: &str,
    auto_route: bool,
    profile_enabled: bool,
    cells: Vec<MatrixCell>,
) -> Result<ParallelMatrixReport, String> {
    let n = cells.len();
    let workers = jobs.clamp(1, n.max(1));
    let archive_str = archive.to_string_lossy().to_string();
    let shared = if n > 1 {
        SharedEventBuffer::try_load(archive)?
    } else {
        None
    };
    let shared_ref = shared.as_ref();

    let (results, wall_ns, sum_worker_wall_ns) = run_jobs_parallel(
        jobs,
        cells,
        |_, (label, cfg, knobs, asset_filter)| -> Result<ParallelEntryReport, String> {
            let t0 = Instant::now();
            let raw_src: Box<dyn DataSource> = match shared_ref {
                Some(buf) => Box::new(buf.full_source()),
                None => crate::data_source::open_replay_auto(&archive_str)?,
            };
            let src: Box<dyn DataSource> = match asset_filter {
                Some(asset) => Box::new(AssetFilterSource {
                    inner: raw_src,
                    asset: asset.clone(),
                    filtered_events: 0,
                }),
                None => raw_src,
            };
            let mut bt = EventBacktester::new(
                BacktestConfig {
                    core: cfg.clone(),
                    tick_ms,
                    tail_ms,
                    hot_params: knobs.clone(),
                    progress: None,
                    auto_route,
                    mode: mode.to_string(),
                },
                src,
            )
            .with_profile(profile_enabled);
            let report = bt.run()?;
            let wall_ms = t0.elapsed().as_secs_f64() * 1_000.0;
            Ok(ParallelEntryReport {
                label: label.clone(),
                wall_ms,
                report,
            })
        },
    );

    let mut entries = Vec::with_capacity(results.len());
    for r in results {
        entries.push(r?);
    }
    let wall_ms = wall_ns as f64 / 1_000_000.0;
    let sum_worker_wall_ms = sum_worker_wall_ns as f64 / 1_000_000.0;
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

    Ok(ParallelMatrixReport {
        axis: axis.to_string(),
        workers,
        wall_ms,
        sum_worker_wall_ms,
        effective_speedup,
        parallel_efficiency_pct,
        entries,
    })
}

/// Parallel Dimension 2: run every strategy in its own isolated `Core` + Lua VM.
/// Each cell is 100% byte-identical (`tradesSha256`) to a standalone serial run.
#[allow(clippy::too_many_arguments)]
pub fn run_parallel_strategies(
    archive: &Path,
    base_cfg: CoreConfig,
    strategies: Vec<String>,
    tick_ms: i64,
    tail_ms: i64,
    knobs: &[(String, String, String)],
    mode: &str,
    jobs: usize,
    profile_enabled: bool,
) -> Result<ParallelMatrixReport, String> {
    let cells = strategies
        .into_iter()
        .map(|strat| {
            let mut c = base_cfg.clone();
            c.enabled_strategies = vec![strat.clone()];
            c.disabled_strategies = Vec::new();
            let k: Vec<(String, String, String)> = knobs
                .iter()
                .filter(|(s, _, _)| s == &strat)
                .cloned()
                .collect();
            (strat, c, k, None)
        })
        .collect();
    run_matrix(
        "strategies",
        archive,
        jobs,
        tick_ms,
        tail_ms,
        mode,
        false,
        profile_enabled,
        cells,
    )
}

/// Parallel Dimension 3: run every asset in its own isolated `Core` + Lua VM.
/// Each cell is 100% byte-identical (`tradesSha256`) to a standalone serial run.
#[allow(clippy::too_many_arguments)]
pub fn run_parallel_assets(
    archive: &Path,
    base_cfg: CoreConfig,
    assets: Vec<String>,
    tick_ms: i64,
    tail_ms: i64,
    knobs: &[(String, String, String)],
    mode: &str,
    auto_route: bool,
    jobs: usize,
    profile_enabled: bool,
) -> Result<ParallelMatrixReport, String> {
    let cells = assets
        .into_iter()
        .map(|asset| {
            let mut c = base_cfg.clone();
            c.assets = vec![asset.clone()];
            (asset.clone(), c, knobs.to_vec(), Some(asset))
        })
        .collect();
    run_matrix(
        "assets",
        archive,
        jobs,
        tick_ms,
        tail_ms,
        mode,
        auto_route,
        profile_enabled,
        cells,
    )
}

/// Parallel Dimension 4: run the Cartesian product of `axes` in parallel across
/// isolated workers. Each cell is 100% byte-identical (`tradesSha256`) to serial.
#[allow(clippy::too_many_arguments)]
pub fn run_parallel_param_grid(
    archive: &Path,
    base_cfg: CoreConfig,
    base_knobs: &[(String, String, String)],
    axes: &[SweepAxis],
    tick_ms: i64,
    tail_ms: i64,
    mode: &str,
    auto_route: bool,
    jobs: usize,
    profile_enabled: bool,
) -> Result<ParallelMatrixReport, String> {
    if axes.is_empty() {
        return Err("parameter sweep requires at least one --backtest-sweep axis".into());
    }
    let mut combos: Vec<(String, Vec<KnobOverride>)> = vec![(String::new(), base_knobs.to_vec())];
    for axis in axes {
        if axis.values.is_empty() {
            return Err(format!(
                "empty sweep values for {}:{}",
                axis.strategy, axis.knob
            ));
        }
        let mut next = Vec::with_capacity(combos.len() * axis.values.len());
        for (lbl, kb) in &combos {
            for val in &axis.values {
                let mut new_kb = kb.clone();
                new_kb.retain(|(s, k, _)| !(s == &axis.strategy && k == &axis.knob));
                new_kb.push((axis.strategy.clone(), axis.knob.clone(), val.clone()));
                let seg = format!("{}={}", axis.knob, val);
                let new_lbl = if lbl.is_empty() {
                    seg
                } else {
                    format!("{lbl},{seg}")
                };
                next.push((new_lbl, new_kb));
            }
        }
        combos = next;
    }

    let cells = combos
        .into_iter()
        .map(|(label, kb)| (label, base_cfg.clone(), kb, None))
        .collect();
    run_matrix(
        "param_grid",
        archive,
        jobs,
        tick_ms,
        tail_ms,
        mode,
        auto_route,
        profile_enabled,
        cells,
    )
}
