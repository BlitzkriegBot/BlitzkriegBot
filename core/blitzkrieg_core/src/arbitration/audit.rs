//! The audit trail (DEV_V0_3 §3.4): every suggestion, approved or rejected,
//! is accounted for in `data/audit/intents.jsonl`.
//!
//! Rules the design fixes here:
//! * one JSON line per intent, except a run of IDENTICAL rejections (same
//!   account, strategy, suggestion, decision and gate traces): its first is a
//!   full line, and the repeats inside the next [`FOLD_WINDOW_MS`] are one
//!   summary line carrying `repeat` / `firstMs` / `lastMs` (absent `repeat` =
//!   one intent), written when the run ends or its window closes. Approved and
//!   modified decisions are never folded. A reader counts `repeat`, not lines;
//! * lines are appended with `O_APPEND` so concurrent
//!   appenders can never fuse two records (#386); a failed write costs one
//!   `tracing::warn!`, never a trade;
//! * rotation at 256 MB per segment: the full segment is renamed to a
//!   UTC-stamped sibling (`intents.jsonl` → `intents.20261116T210000Z.jsonl`)
//!   and the next intent starts a fresh file, so the log cannot grow without
//!   bound (#1199 P1-11). Rotated segments are kept on disk; the audit sink
//!   itself has no disk floor — the event archive owns deletion policy;
//! * `INTENT_DECISION` pushes are THROTTLED, per `(strategy, gate, reason)`
//!   key, to at most one per second — a rejection storm can produce thousands
//!   of intents a second. The push fold and the audit fold are independent:
//!   every intent still counts in the audit.

use super::{Decision, GateTrace};
use crate::data_source::next_segment_path;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

/// 256 MB per intent-audit segment — mirrors the event archive's segment
/// discipline (`config.event_archive_rotate_mb`, DEV §5.3). Fixed, not a knob:
/// an un-rotated 566 MB audit log is exactly what #1199 P1-11 found in
/// production.
const INTENT_ROTATE_BYTES: u64 = 256 * 1024 * 1024;

/// One audited suggestion, exactly the §3.4 shape. The serde spelling here is
/// load-bearing: `intent.audit.tail` filters on `accountId` / `strategy` /
/// `decision.status`, and the panel reads `gates[].detail` verbatim (§13.4).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentAuditRecord {
    pub ts_ms: i64,
    pub account_id: String,
    pub strategy: String,
    pub intent_id: String,
    /// The suggestion as submitted (reserved keys already stripped, §2.4).
    pub intent: serde_json::Value,
    pub decision: Decision,
    pub gates: Vec<GateTrace>,
    pub latency_us: u64,
    /// Present only on a summary line: this line stands for `repeat`
    /// identical rejections between `firstMs` and `lastMs` (absent = one).
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub fold: Option<FoldSpan>,
}

/// A run of identical rejections folded into one summary line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldSpan {
    pub repeat: u64,
    pub first_ms: i64,
    pub last_ms: i64,
}

/// Identical rejections inside this window after a written line are folded
/// into one summary line; the window restarts with the next written line.
pub const FOLD_WINDOW_MS: i64 = 1_000;

/// Open runs kept at once (distinct rejected decisions inside one window).
/// Past it every open run is written out, so memory stays bounded however
/// many strategies, accounts or suggestions are being refused.
const MAX_OPEN_FOLDS: usize = 256;

/// Everything that makes two rejections the same decision: the account,
/// strategy, the suggestion as submitted, the decision and every gate trace.
/// Only the timestamp, the intent id and the latency may differ.
fn fold_identity(r: &IntentAuditRecord) -> Option<Vec<u8>> {
    serde_json::to_vec(&(&r.account_id, &r.strategy, &r.intent, &r.decision, &r.gates)).ok()
}

/// The run that follows the last written rejection.
#[derive(Debug)]
struct Fold {
    window_start_ms: i64,
    /// The written line the repeats are identical to.
    template: Option<IntentAuditRecord>,
    repeat: u64,
    first_ms: i64,
    last_ms: i64,
    last_intent_id: String,
    last_latency_us: u64,
}

impl Fold {
    fn new(written: &IntentAuditRecord) -> Self {
        Self {
            window_start_ms: written.ts_ms,
            template: Some(written.clone()),
            repeat: 0,
            first_ms: 0,
            last_ms: 0,
            last_intent_id: String::new(),
            last_latency_us: 0,
        }
    }

    fn absorb(&mut self, r: &IntentAuditRecord) {
        if self.repeat == 0 {
            self.first_ms = r.ts_ms;
        }
        self.repeat += 1;
        self.last_ms = r.ts_ms;
        self.last_intent_id.clone_from(&r.intent_id);
        self.last_latency_us = r.latency_us;
    }

    /// The summary line, or `None` when nothing was folded.
    fn summary(self) -> Option<IntentAuditRecord> {
        if self.repeat == 0 {
            return None;
        }
        let mut line = self.template?;
        line.ts_ms = self.last_ms;
        line.intent_id = self.last_intent_id;
        line.latency_us = self.last_latency_us;
        line.fold = Some(FoldSpan {
            repeat: self.repeat,
            first_ms: self.first_ms,
            last_ms: self.last_ms,
        });
        Some(line)
    }
}

/// Where the pushes fold. `throttle` returns `Some(folded_count)` when the
/// caller may emit ONE push for the key now — every suppressed decision is
/// still audited; only the push is folded.
#[derive(Debug)]
struct ThrottleState {
    /// `i64::MIN` = never sent (0 is a legitimate timestamp, and a test that
    /// starts its clock at 0 must still fold).
    last_sent_ms: i64,
    folded: u64,
}

/// The audit sink: sequence numbers, the JSONL writer, and the push throttle.
/// Owned by `Core`; `enabled = false` (`--no-intent-audit`) silences only the
/// WRITES — the gates themselves keep running (P1 proves both settings hit
/// the same economic baseline).
#[derive(Debug)]
pub struct AuditSink {
    pub enabled: bool,
    pub path: PathBuf,
    pub account_id: String,
    next_seq: u64,
    throttles: HashMap<(String, String, String), ThrottleState>,
    /// Size of the segment currently being written, in bytes. Lazily seeded
    /// from the actual file on the first write (a pre-oversized file rotates
    /// on the very first record), and updated on every successful append.
    segment_bytes: u64,
    /// Whether `segment_bytes` has been seeded from disk yet.
    segment_seeded: bool,
    /// Per-segment ceiling: 256 MB (see `INTENT_ROTATE_BYTES`).
    rotate_bytes: u64,
    /// Open runs of identical rejections, one per decision identity, each
    /// holding the repeats since its written line. Bounded by
    /// [`MAX_OPEN_FOLDS`].
    folds: HashMap<Vec<u8>, Fold>,
    /// Background writer (live/dry server): the append and any rotation run
    /// off the trading lock, in record order. `None` = inline (CLI, replay,
    /// tests).
    writer: Option<std::sync::Arc<crate::async_persist::AsyncPersistWorker>>,
}

impl Drop for AuditSink {
    /// A sink that goes away (CLI, replay, tests) still writes its pending
    /// summary line; the server flushes explicitly before draining its writer.
    fn drop(&mut self) {
        self.flush_fold();
    }
}

/// The one push the throttle lets through, ready for the `INTENT_DECISION`
/// event (§12.3).
#[derive(Debug, Clone)]
pub struct DecisionPush {
    pub strategy: String,
    pub intent_id: String,
    pub status: String,
    pub gate: String,
    pub detail: String,
    pub ts_ms: i64,
    /// How many decisions this single push summarizes (≥ 1). Additive field
    /// on top of the §12.3 example — the fold has to be observable.
    pub count: u64,
}

impl AuditSink {
    pub fn new(account_id: impl Into<String>) -> Self {
        Self {
            enabled: true,
            path: PathBuf::from("data/audit/intents.jsonl"),
            account_id: account_id.into(),
            next_seq: 0,
            throttles: HashMap::new(),
            segment_bytes: 0,
            segment_seeded: false,
            rotate_bytes: INTENT_ROTATE_BYTES,
            folds: HashMap::new(),
            writer: None,
        }
    }

    /// Route this sink's file writes through the background writer. Every
    /// record is still one `write_all` of one line, in order.
    pub fn set_writer(&mut self, writer: std::sync::Arc<crate::async_persist::AsyncPersistWorker>) {
        self.writer = Some(writer);
    }

    /// One intent id per audited suggestion (unique within the process).
    fn next_intent_id(&mut self) -> String {
        self.next_seq += 1;
        format!("i{:08}", self.next_seq)
    }

    /// Build the record for one arbitrated suggestion and append it. Returns
    /// the record (the caller emits the throttled push from the same fields);
    /// a failed append warns ONCE and never blocks the trade.
    ///
    /// E28: `account_id` is the account the SUGGESTION itself names (§9.2 —
    /// the record attributes the decision to the account whose money was
    /// judged), stamped per call rather than fixed at sink construction.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        ts_ms: i64,
        account_id: &str,
        strategy: &str,
        intent: &serde_json::Value,
        decision: &Decision,
        gates: &[GateTrace],
        latency_us: u64,
    ) -> IntentAuditRecord {
        let record = IntentAuditRecord {
            ts_ms,
            account_id: account_id.to_string(),
            strategy: strategy.to_string(),
            intent_id: self.next_intent_id(),
            intent: intent.clone(),
            decision: decision.clone(),
            gates: gates.to_vec(),
            latency_us,
            fold: None,
        };
        if self.enabled {
            let fold_key = matches!(record.decision, Decision::Rejected { .. })
                .then(|| fold_identity(&record))
                .flatten();
            let Some(key) = fold_key else {
                self.write_line(&record);
                return record;
            };
            if let Some(fold) = self.folds.get_mut(&key) {
                if ts_ms.saturating_sub(fold.window_start_ms) < FOLD_WINDOW_MS {
                    fold.absorb(&record);
                    return record;
                }
                // This decision's window has closed: its repeats land before
                // the next full line of the same decision.
                if let Some(fold) = self.folds.remove(&key)
                    && let Some(line) = fold.summary()
                {
                    self.write_line(&line);
                }
            }
            if self.folds.len() >= MAX_OPEN_FOLDS {
                self.flush_fold();
            }
            self.write_line(&record);
            self.folds.insert(key, Fold::new(&record));
        }
        record
    }

    /// Write any folded repeats whose window has closed. Called from the
    /// maintenance pass so a run's summary line lands within about a window
    /// of its last repeat even when no other decision follows.
    pub fn flush_due(&mut self, now_ms: i64) {
        if self.folds.is_empty() {
            return;
        }
        let closed: Vec<Vec<u8>> = self
            .folds
            .iter()
            .filter(|(_, f)| now_ms.saturating_sub(f.window_start_ms) >= FOLD_WINDOW_MS)
            .map(|(k, _)| k.clone())
            .collect();
        let runs: Vec<Fold> = closed.iter().filter_map(|k| self.folds.remove(k)).collect();
        self.write_summaries(runs);
    }

    /// Write every open run's summary line (those that absorbed repeats) and
    /// close all runs.
    pub fn flush_fold(&mut self) {
        let runs: Vec<Fold> = self.folds.drain().map(|(_, f)| f).collect();
        self.write_summaries(runs);
    }

    /// Summary lines in the order their last repeat happened.
    fn write_summaries(&mut self, runs: Vec<Fold>) {
        let mut lines: Vec<IntentAuditRecord> =
            runs.into_iter().filter_map(Fold::summary).collect();
        lines.sort_by_key(|l| l.ts_ms);
        for line in &lines {
            self.write_line(line);
        }
    }

    /// Append one record as one line (inline or on the background writer),
    /// rotating the segment at its ceiling.
    fn write_line(&mut self, record: &IntentAuditRecord) {
        let ts_ms = record.ts_ms;

        let mut buf = match serde_json::to_vec(&record) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    target: "strategy",
                    error = %e,
                    "intent audit: record failed to serialize (trading continues)"
                );
                return;
            }
        };
        buf.push(b'\n');
        let n = buf.len() as u64;
        // Lazily seed the segment size from the actual file before this
        // write (a pre-oversized segment rotates on the very first record);
        // seeding in `new` would stat the default relative path, which a
        // test may override afterwards.
        if !self.segment_seeded {
            self.segment_bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            self.segment_seeded = true;
        }
        if let Some(writer) = self.writer.clone() {
            self.segment_bytes += n;
            let rotate_to = (self.rotate_bytes > 0 && self.segment_bytes >= self.rotate_bytes)
                .then(|| next_segment_path(&self.path, ts_ms));
            if rotate_to.is_some() {
                self.segment_bytes = 0;
            }
            let path = self.path.clone();
            writer.enqueue_io(move || append_line_then_rotate(&path, &buf, rotate_to));
            return;
        }
        if !append_line(&self.path, &buf) {
            return;
        }
        // Same O_APPEND single-write contract as `crate::jsonl::append`
        // (#386): one write() lands at the current end atomically. We write
        // directly instead of via `jsonl::append` so the byte count feeds
        // the rotation ceiling below without a second serialization.
        self.segment_bytes += n;
        if self.rotate_bytes > 0 && self.segment_bytes >= self.rotate_bytes {
            self.rotate(ts_ms);
        }
    }

    /// Close the current segment under a UTC-stamped sibling name and let the
    /// next record start a fresh `path`. The rotated file is never altered — it
    /// is only renamed away.
    fn rotate(&mut self, stamp_ms: i64) {
        let rotated = next_segment_path(&self.path, stamp_ms);
        if let Err(e) = std::fs::rename(&self.path, &rotated) {
            tracing::warn!(
                path = %self.path.display(),
                target = %rotated.display(),
                error = %e,
                "intent audit: rotate failed; keeping the current segment"
            );
            return;
        }
        let wrote = self.segment_bytes;
        self.segment_bytes = 0;
        tracing::info!(
            path = %self.path.display(),
            rotated = %rotated.display(),
            bytes = wrote,
            "intent audit rotated"
        );
    }

    #[cfg(test)]
    pub(crate) fn set_rotate_bytes_for_test(&mut self, bytes: u64) {
        self.rotate_bytes = bytes;
    }

    /// Fold pushes for `(strategy, gate, reason)`: at most ONE per second per
    /// key. `Some(count)` = emit now (count decisions folded into it).
    pub fn throttle(
        &mut self,
        strategy: &str,
        gate: &str,
        reason: &str,
        now_ms: i64,
    ) -> Option<u64> {
        const WINDOW_MS: i64 = 1000;
        let key = (strategy.to_string(), gate.to_string(), reason.to_string());
        let state = self.throttles.entry(key).or_insert(ThrottleState {
            last_sent_ms: i64::MIN,
            folded: 0,
        });
        if now_ms.saturating_sub(state.last_sent_ms) < WINDOW_MS {
            state.folded += 1;
            return None;
        }
        let count = state.folded + 1;
        state.last_sent_ms = now_ms;
        state.folded = 0;
        Some(count)
    }

    /// The push for a decision, with the gate/detail the §12.3 event carries:
    /// the REJECTING gate for a rejection, the last gate otherwise.
    pub fn push_for(record: &IntentAuditRecord, count: u64) -> DecisionPush {
        let (gate, detail) = match &record.decision {
            Decision::Rejected { gate, detail, .. } => {
                (format!("{gate:?}").to_uppercase(), detail.clone())
            }
            _ => record
                .gates
                .last()
                .map(|g| (format!("{:?}", g.gate).to_uppercase(), g.detail.clone()))
                .unwrap_or_else(|| ("UNKNOWN".into(), String::new())),
        };
        DecisionPush {
            strategy: record.strategy.clone(),
            intent_id: record.intent_id.clone(),
            status: record.decision.status().to_string(),
            gate,
            detail,
            ts_ms: record.ts_ms,
            count,
        }
    }
}

/// One `write_all` of one line with `O_APPEND`, creating the directory first.
/// Shared by the inline and the background path so both keep the same
/// single-write contract. A failure warns and returns `false`; it never
/// reaches the trade.
fn append_line(path: &std::path::Path, line: &[u8]) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let appended = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(line));
    if let Err(e) = appended {
        tracing::warn!(
            target: "strategy",
            error = %e,
            path = %path.display(),
            "intent audit append failed (trading continues): {}",
            path.display()
        );
        return false;
    }
    true
}

/// The background half of [`AuditSink::record`]: one `write_all` of one line
/// (`O_APPEND`), then the segment rotation the sink decided on, if any. A
/// failure warns and never reaches the trade.
fn append_line_then_rotate(path: &std::path::Path, line: &[u8], rotate_to: Option<PathBuf>) {
    if !append_line(path, line) {
        return;
    }
    if let Some(rotated) = rotate_to {
        match std::fs::rename(path, &rotated) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                rotated = %rotated.display(),
                "intent audit rotated"
            ),
            Err(e) => tracing::warn!(
                path = %path.display(),
                target = %rotated.display(),
                error = %e,
                "intent audit: rotate failed; keeping the current segment"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arbitration::{GateId, GateOutcome, GateTrace, RejectReason};
    use rust_decimal_macros::dec;

    #[test]
    fn the_background_writer_keeps_one_line_per_intent_in_order_and_rotates() {
        let dir = std::env::temp_dir().join(format!(
            "bk-intent-audit-offload-{}-{}",
            std::process::id(),
            blitzkrieg_market_api::net::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut sink = AuditSink::new("default");
        sink.path = dir.join("intents.jsonl");
        let worker = std::sync::Arc::new(crate::async_persist::AsyncPersistWorker::spawn());
        sink.set_writer(std::sync::Arc::clone(&worker));
        let rec = rejected_record(1);
        // Distinct suggestions: identical rejections would fold into one
        // summary line, and this test is about order and rotation.
        for i in 0..5 {
            sink.record(
                1_700_000_000_000 + i,
                "default",
                "probe",
                &serde_json::json!({"token": "UP", "seq": i}),
                &rec.decision,
                &rec.gates,
                1,
            );
        }
        worker.flush();
        let text = std::fs::read_to_string(&sink.path).unwrap();
        let ids: Vec<String> = text
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["intentId"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            ids,
            [
                "i00000001",
                "i00000002",
                "i00000003",
                "i00000004",
                "i00000005"
            ]
        );

        // A tiny ceiling: the next record lands, then its segment is renamed away.
        sink.set_rotate_bytes_for_test(1);
        sink.record(
            1_700_000_100_000,
            "default",
            "probe",
            &serde_json::json!({"token": "UP", "seq": 5}),
            &rec.decision,
            &rec.gates,
            1,
        );
        worker.flush();
        assert!(!sink.path.exists(), "the full segment was rotated away");
        let rotated: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(rotated.len(), 1);
        let kept = std::fs::read_to_string(rotated[0].path()).unwrap();
        assert_eq!(kept.lines().count(), 6, "rotation renames, never rewrites");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rejected_record(ts_ms: i64) -> IntentAuditRecord {
        IntentAuditRecord {
            ts_ms,
            account_id: "default".into(),
            strategy: "probe".into(),
            intent_id: "i00000001".into(),
            intent: serde_json::json!({"token": "UP", "price": "1.5"}),
            decision: Decision::Rejected {
                reason: RejectReason::OutOfPriceBand,
                gate: GateId::Legality,
                detail: "prediction price must be in (0,1]".into(),
            },
            gates: vec![GateTrace {
                gate: GateId::Legality,
                outcome: GateOutcome::Reject,
                detail: "prediction price must be in (0,1]".into(),
            }],
            latency_us: 3,
            fold: None,
        }
    }

    /// The rejection-storm acceptance (§14.1 E25): 4000 rejections in one
    /// second are ALL accounted for in the audit (nothing dropped: the first is
    /// a full line, the identical repeats one summary line whose `repeat`
    /// counts them), while the pushes for the same `(strategy, gate, reason)`
    /// fold to ≤ 1 per second.
    #[test]
    fn a_rejection_storm_audits_every_intent_and_folds_the_pushes() {
        let mut sink = AuditSink::new("default");
        let dir = std::env::temp_dir().join(format!("bk-e25-audit-{}", std::process::id()));
        sink.path = dir.join("intents.jsonl");
        let _ = std::fs::remove_file(&sink.path);

        let mut pushes = 0u64;
        for i in 0..4000i64 {
            // All 4000 inside the SAME throttle second (ts 0..1000).
            let ts = i / 4;
            let record = sink.record(
                ts,
                "default",
                "probe",
                &serde_json::json!({"token": "UP", "price": "1.5"}),
                &rejected_record(ts).decision,
                &rejected_record(ts).gates,
                3,
            );
            if sink
                .throttle(&record.strategy, "LEGALITY", "OUT_OF_PRICE_BAND", ts)
                .is_some()
            {
                pushes += 1;
            }
        }
        assert_eq!(pushes, 1, "one second, one key, ONE push");

        sink.flush_fold();
        let rows = audit_rows(&sink.path);
        assert_eq!(rows.len(), 2, "one full line, one summary line");
        assert_eq!(intent_count(&rows), 4000, "every intent is accounted for");
        assert!(
            rows[0].get("repeat").is_none(),
            "the first line is a plain record"
        );
        assert_eq!(rows[1]["repeat"], 3999);
        assert_eq!(rows[1]["firstMs"], 0);
        assert_eq!(rows[1]["lastMs"], 999);
        assert_eq!(rows[1]["tsMs"], 999);
        assert_eq!(
            rows[1]["intentId"], "i00004000",
            "the summary names the last intent"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn audit_rows(path: &std::path::Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Intents a set of rows stands for: `repeat` on a summary line, else one.
    fn intent_count(rows: &[serde_json::Value]) -> u64 {
        rows.iter()
            .map(|r| r.get("repeat").and_then(|v| v.as_u64()).unwrap_or(1))
            .sum()
    }

    fn fold_sink(tag: &str) -> (AuditSink, std::path::PathBuf) {
        let mut sink = AuditSink::new("default");
        let dir = std::env::temp_dir().join(format!("bk-audit-fold-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        sink.path = dir.join("intents.jsonl");
        (sink, dir)
    }

    fn reject(sink: &mut AuditSink, ts: i64, price: &str) {
        let r = rejected_record(ts);
        sink.record(
            ts,
            "default",
            "probe",
            &serde_json::json!({"token": "UP", "price": price}),
            &r.decision,
            &r.gates,
            3,
        );
    }

    /// Interleaved refusals (several strategies or suggestions refused on the
    /// same cycle) fold per decision: each keeps its own run, and a
    /// different suggestion is never folded into another.
    #[test]
    fn interleaved_rejections_fold_per_decision() {
        let (mut sink, dir) = fold_sink("interleave");
        reject(&mut sink, 0, "1.5");
        reject(&mut sink, 5, "1.7");
        reject(&mut sink, 10, "1.5");
        reject(&mut sink, 15, "1.7");
        reject(&mut sink, 20, "1.5");
        sink.flush_fold();
        let rows = audit_rows(&sink.path);
        let shape: Vec<_> = rows
            .iter()
            .map(|r| (r["intent"]["price"].clone(), r.get("repeat").cloned()))
            .collect();
        assert_eq!(
            shape,
            [
                (serde_json::json!("1.5"), None),
                (serde_json::json!("1.7"), None),
                (serde_json::json!("1.7"), Some(serde_json::json!(1))),
                (serde_json::json!("1.5"), Some(serde_json::json!(2))),
            ],
            "full lines first, then each run's summary in last-repeat order"
        );
        assert_eq!(intent_count(&rows), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The number of open runs is bounded: past the cap they are all written
    /// out and nothing is lost.
    #[test]
    fn open_runs_are_bounded_and_lose_nothing() {
        let (mut sink, dir) = fold_sink("bound");
        let n = MAX_OPEN_FOLDS as i64 + 10;
        for round in 0..2 {
            for i in 0..n {
                reject(&mut sink, round, &format!("0.{i:04}"));
            }
        }
        assert!(sink.folds.len() <= MAX_OPEN_FOLDS);
        sink.flush_fold();
        assert_eq!(intent_count(&audit_rows(&sink.path)), 2 * n as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The window starts at the written line: a repeat past it is written in
    /// full and starts the next window.
    #[test]
    fn a_repeat_past_the_window_is_written_in_full() {
        let (mut sink, dir) = fold_sink("window");
        reject(&mut sink, 0, "1.5");
        reject(&mut sink, 500, "1.5");
        reject(&mut sink, FOLD_WINDOW_MS, "1.5");
        sink.flush_fold();
        let rows = audit_rows(&sink.path);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1]["repeat"], 1);
        assert_eq!(rows[1]["tsMs"], 500);
        assert!(rows[2].get("repeat").is_none());
        assert_eq!(rows[2]["tsMs"], FOLD_WINDOW_MS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With no further decision, the maintenance flush writes the summary
    /// once the window has closed, and not before.
    #[test]
    fn the_maintenance_flush_writes_a_closed_run() {
        let (mut sink, dir) = fold_sink("due");
        reject(&mut sink, 0, "1.5");
        reject(&mut sink, 100, "1.5");
        sink.flush_due(500);
        assert_eq!(audit_rows(&sink.path).len(), 1, "the window is still open");
        sink.flush_due(FOLD_WINDOW_MS);
        let rows = audit_rows(&sink.path);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["repeat"], 1);
        assert_eq!(rows[1]["firstMs"], 100);
        assert_eq!(rows[1]["intentId"], "i00000002");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sink that goes away still writes its pending summary.
    #[test]
    fn dropping_the_sink_writes_the_pending_summary() {
        let (mut sink, dir) = fold_sink("drop");
        reject(&mut sink, 0, "1.5");
        reject(&mut sink, 1, "1.5");
        let path = sink.path.clone();
        drop(sink);
        assert_eq!(intent_count(&audit_rows(&path)), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A disabled sink (`--no-intent-audit`) writes nothing — and that is the
    /// ONLY thing it changes (P1: both settings hit the same baseline).
    #[test]
    fn a_disabled_sink_writes_nothing() {
        let mut sink = AuditSink::new("default");
        sink.enabled = false;
        let dir = std::env::temp_dir().join(format!("bk-e25-audit-off-{}", std::process::id()));
        sink.path = dir.join("intents.jsonl");
        let record = sink.record(
            0,
            "default",
            "probe",
            &serde_json::json!({}),
            &rejected_record(0).decision,
            &[],
            0,
        );
        assert_eq!(record.intent_id, "i00000001", "ids keep flowing");
        assert!(!sink.path.exists(), "no file is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The push carries the §12.3 fields verbatim; the DECIMAL intent values
    /// survive as strings (prices are decimals, never floats — same rule as
    /// the rest of the wire).
    #[test]
    fn push_carries_the_rejecting_gate_and_verbatim_detail() {
        let record = rejected_record(1758888000123);
        let push = AuditSink::push_for(&record, 3);
        assert_eq!(push.status, "REJECTED");
        assert_eq!(push.gate, "LEGALITY");
        assert_eq!(push.detail, "prediction price must be in (0,1]");
        assert_eq!(push.count, 3);
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["accountId"], "default");
        assert_eq!(json["decision"]["status"], "REJECTED");
        assert_eq!(json["decision"]["reason"], "OUT_OF_PRICE_BAND");
        assert_eq!(json["gates"][0]["gate"], "LEGALITY");
        assert!(json["latencyUs"].is_u64());
    }

    /// Sanity: an approved decision's push names the LAST gate (physics), and
    /// the throttle re-opens after the one-second window.
    #[test]
    fn throttle_reopens_after_the_window() {
        let mut sink = AuditSink::new("default");
        assert_eq!(sink.throttle("s", "LEGALITY", "R", 0), Some(1));
        assert_eq!(sink.throttle("s", "LEGALITY", "R", 500), None);
        assert_eq!(sink.throttle("s", "LEGALITY", "R", 999), None);
        assert_eq!(
            sink.throttle("s", "LEGALITY", "R", 1000),
            Some(3),
            "the folded count surfaces (3 decisions, one push)"
        );
        // A different key never folds into the first.
        assert_eq!(sink.throttle("s", "RISK", "R", 1000), Some(1));
    }

    /// The probe strategy's decimal book prices survive the audit round-trip:
    /// `serde_json::Value` intent + decimal-string prices read back exactly.
    #[test]
    fn decimal_prices_stay_exact_strings_in_the_record() {
        let mut sink = AuditSink::new("default");
        let dir = std::env::temp_dir().join(format!("bk-e25-audit-dec-{}", std::process::id()));
        sink.path = dir.join("intents.jsonl");
        sink.record(
            0,
            "default",
            "probe",
            &serde_json::json!({"price": dec!(0.40).to_string()}),
            &rejected_record(0).decision,
            &[],
            1,
        );
        let line = std::fs::read_to_string(&sink.path).unwrap();
        assert!(line.contains("\"price\":\"0.40\""), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1199 P1-11: a segment that reaches the per-segment ceiling is rotated
    /// to a UTC-stamped sibling and the next record starts a fresh file; no
    /// intent line is lost and ids keep flowing across the rotation.
    #[test]
    fn audit_rotates_the_full_segment_and_streams_keep_flowing() {
        let mut sink = AuditSink::new("default");
        sink.rotate_bytes = 400; // force rotation inside the test
        // Unique scratch dir: `a_rejection_storm` uses `bk-e25-audit-{pid}`,
        // tests in the same binary run in parallel and must not share it.
        let dir = std::env::temp_dir().join(format!("bk-e25-audit-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        sink.path = dir.join("intents.jsonl");
        let base: i64 = 1_757_851_200_000;
        let mut ids = Vec::new();
        for i in 0..7u64 {
            let ts = base + (i as i64) * 1000;
            let record = sink.record(
                ts,
                "default",
                "probe",
                &serde_json::json!({"token": "UP", "i": i}),
                &rejected_record(ts).decision,
                &rejected_record(ts).gates,
                3,
            );
            ids.push(record.intent_id.clone());
        }
        // The live file plus three rotated siblings (a rotation happens every
        // other record at this size).
        let mut segs: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        segs.sort();
        assert_eq!(
            segs.len(),
            4,
            "live file + three rotated segments: {segs:?}"
        );
        let mut live = String::new();
        let mut all = String::new();
        for seg in &segs {
            let content = std::fs::read_to_string(seg).unwrap();
            all.push_str(&content);
            if *seg == sink.path {
                live = content;
            }
        }
        assert!(!live.is_empty(), "the fresh segment receives new records");
        assert_eq!(
            all.lines().count(),
            7,
            "no intent line is lost across rotation"
        );
        for id in &ids {
            assert!(
                all.contains(&format!("\"intentId\":\"{id}\"")),
                "intent id {id} survived rotation"
            );
        }
        // The tail contract names the live path, which exists right after
        // rotation (ipc/server/handlers/intent.rs reads via jsonl::tail_filtered).
        assert!(sink.path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
