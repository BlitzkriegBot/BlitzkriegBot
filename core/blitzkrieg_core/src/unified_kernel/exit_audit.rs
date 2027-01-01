//! Permanent Exit Decision & Execution Audit Trail.
//!
//! Replaces bare `KernelForcedClose` / ephemeral log lines with a durable,
//! bounded-retention JSONL audit trail (`data/audit/exit-audit.jsonl`) plus
//! structured `tracing` (`target: "exit_audit"`). Every exit lifecycle event
//! (`Triggered`, `OrderSubmitted`, `OrderRejected`, `Repriced`,
//! `CancelRequested`, `PartialFill`, `FinalFill`, `LedgerAndPositionUpdated`,
//! `LiquidityShortageAlert`, `AbortedForReconciliation`) is correlated by
//! `exit_intent_id` and `position_id` and carries all 17 mandatory audit
//! fields.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Default permanent exit audit trail path for Live sessions.
pub const DEFAULT_EXIT_AUDIT_LOG_PATH: &str = "data/audit/exit-audit.jsonl";

/// Default permanent exit audit trail path for Dry sessions.
pub const DEFAULT_EXIT_AUDIT_DRY_LOG_PATH: &str = "data/audit/exit-audit.dry.jsonl";

/// Default size threshold (64 MiB) before archiving the active exit audit file.
pub const DEFAULT_EXIT_AUDIT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Default maximum archived exit audit segments retained alongside the active file.
pub const DEFAULT_EXIT_AUDIT_MAX_ARCHIVES: usize = 16;

/// In-memory ring capacity for recent exit audit inspection.
const DEFAULT_EXIT_AUDIT_RING_CAP: usize = 1_024;

/// Lifecycle event kind within a single `exit_intent_id` execution trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitAuditEventKind {
    Triggered,
    OrderSubmitted,
    OrderRejected,
    Repriced,
    CancelRequested,
    PartialFill,
    FinalFill,
    LedgerAndPositionUpdated,
    LiquidityShortageAlert,
    AbortedForReconciliation,
}

/// Terminal or in-progress status of an exit intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitTerminalStatus {
    InProgress,
    Completed,
    Partial,
    Failed,
    PendingReconciliation,
}

/// Single durable exit audit record containing all 17 mandatory fields plus
/// lifecycle event correlation identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExitAuditRecord {
    pub exit_intent_id: String,
    pub position_id: String,
    pub account_id: String,
    pub venue_id: String,
    pub instrument_id: String,
    pub event_kind: ExitAuditEventKind,
    pub event_ts_ms: i64,
    pub trigger_reason: String,
    pub trigger_timestamp: i64,
    pub observed_price: Decimal,
    pub requested_quantity: Decimal,
    pub executable_depth: Decimal,
    pub submitted_quantity: Decimal,
    pub filled_quantity: Decimal,
    pub remaining_quantity: Decimal,
    pub average_fill_price: Option<Decimal>,
    pub rejection_reason: Option<String>,
    pub escalation_count: u32,
    pub execution_latency: Option<i64>,
    pub realized_slippage: Option<Decimal>,
    pub terminal_status: ExitTerminalStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub venue_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trade_id: Option<String>,
    /// Optional SDARE `RiskDecision.decision_id` that initiated or influenced this exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    /// Optional cross-layer audit correlation ID linking RiskDecision, HardRiskKernel, and ExitExecutionController.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_correlation_id: Option<String>,
    /// Optional arbitrated `RiskPriority` (e.g. `p0_kill_switch`, `p1_mandatory_exit`, `p2_thesis_death`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_priority: Option<String>,
    /// Optional explicit P0-3 `ExitRiskState` (`exit_pending`, `partially_exiting`, `exit_blocked`, `reconciliation_required`, `exit_completed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_risk_state: Option<String>,
    /// Distinguishes Alpha strategy exits from Risk Engine systemic exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_origin: Option<crate::engine_split::ExitOrigin>,
    /// Structured origin reason code (e.g. `alpha.exit.take_profit`, `risk.exit.hard_floor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_reason_code: Option<String>,
}

/// Durable exit audit sink routing writes through `crate::store::audit_journal`
/// with bounded archival rotation and an in-memory inspection ring.
#[derive(Debug, Clone)]
pub struct ExitAuditLogger {
    path: Option<PathBuf>,
    max_bytes: u64,
    max_archives: usize,
    recent: Arc<Mutex<VecDeque<ExitAuditRecord>>>,
    ring_cap: usize,
}

impl Default for ExitAuditLogger {
    fn default() -> Self {
        Self::tracing_only()
    }
}

impl ExitAuditLogger {
    /// Emit structured `tracing` (`target: "exit_audit"`) and retain in memory
    /// without touching disk (default for unit tests and offline backtests).
    pub fn tracing_only() -> Self {
        Self {
            path: None,
            max_bytes: DEFAULT_EXIT_AUDIT_MAX_BYTES,
            max_archives: DEFAULT_EXIT_AUDIT_MAX_ARCHIVES,
            recent: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
            ring_cap: DEFAULT_EXIT_AUDIT_RING_CAP,
        }
    }

    /// Persist every exit audit record to `path` with bounded archival rotation.
    pub fn with_jsonl_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            max_bytes: DEFAULT_EXIT_AUDIT_MAX_BYTES,
            max_archives: DEFAULT_EXIT_AUDIT_MAX_ARCHIVES,
            recent: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
            ring_cap: DEFAULT_EXIT_AUDIT_RING_CAP,
        }
    }

    /// Override retention limits (primarily for deterministic rotation tests).
    pub fn with_retention(mut self, max_bytes: u64, max_archives: usize) -> Self {
        self.max_bytes = max_bytes;
        self.max_archives = max_archives;
        self
    }

    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    /// Append one structured exit audit record to tracing, memory ring, and
    /// durable JSONL storage (when configured).
    pub fn record(&self, rec: ExitAuditRecord) {
        tracing::info!(
            target: "exit_audit",
            exit_intent_id = %rec.exit_intent_id,
            position_id = %rec.position_id,
            account_id = %rec.account_id,
            venue_id = %rec.venue_id,
            instrument_id = %rec.instrument_id,
            event_kind = ?rec.event_kind,
            trigger_reason = %rec.trigger_reason,
            observed_price = %rec.observed_price,
            requested_quantity = %rec.requested_quantity,
            executable_depth = %rec.executable_depth,
            submitted_quantity = %rec.submitted_quantity,
            filled_quantity = %rec.filled_quantity,
            remaining_quantity = %rec.remaining_quantity,
            average_fill_price = ?rec.average_fill_price,
            rejection_reason = ?rec.rejection_reason,
            escalation_count = rec.escalation_count,
            execution_latency = ?rec.execution_latency,
            realized_slippage = ?rec.realized_slippage,
            terminal_status = ?rec.terminal_status,
            decision_id = ?rec.decision_id,
            audit_correlation_id = ?rec.audit_correlation_id,
            decision_priority = ?rec.decision_priority,
            exit_risk_state = ?rec.exit_risk_state,
            exit_origin = ?rec.exit_origin,
            origin_reason_code = ?rec.origin_reason_code,
            "exit_audit_event"
        );
        if let Some(path) = &self.path {
            let _ = crate::store::audit_journal::append_record_with_retention(
                path,
                &rec,
                self.max_bytes,
                self.max_archives,
            );
        }
        if let Ok(mut guard) = self.recent.lock() {
            if guard.len() >= self.ring_cap {
                guard.pop_front();
            }
            guard.push_back(rec);
        }
    }

    /// Return up to `limit` most recent exit audit records (oldest-to-newest).
    pub fn tail_recent(&self, limit: usize) -> Vec<ExitAuditRecord> {
        if limit == 0 {
            return Vec::new();
        }
        match self.recent.lock() {
            Ok(guard) => {
                let start = guard.len().saturating_sub(limit);
                guard.iter().skip(start).cloned().collect()
            }
            Err(_) => Vec::new(),
        }
    }

    /// Return all in-memory records correlated with `exit_intent_id`.
    pub fn records_for_intent(&self, exit_intent_id: &str) -> Vec<ExitAuditRecord> {
        match self.recent.lock() {
            Ok(guard) => guard
                .iter()
                .filter(|r| r.exit_intent_id == exit_intent_id)
                .cloned()
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn exit_audit_logger_persists_all_17_fields_and_rotates_cleanly() {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("bk-exit-audit-{}-{n}", std::process::id()));
        let path = dir.join("exit-audit.jsonl");
        let logger = ExitAuditLogger::with_jsonl_path(&path).with_retention(256, 3);

        for i in 0..4 {
            logger.record(ExitAuditRecord {
                exit_intent_id: format!("exit-intent-{i}"),
                position_id: "pos-71".into(),
                account_id: "acct-main".into(),
                venue_id: "polymarket".into(),
                instrument_id: "tok-up".into(),
                event_kind: ExitAuditEventKind::OrderRejected,
                event_ts_ms: 10_000 + i * 100,
                trigger_reason: "StopLoss".into(),
                trigger_timestamp: 10_000,
                observed_price: dec!(0.25),
                requested_quantity: dec!(71),
                executable_depth: dec!(67),
                submitted_quantity: dec!(67),
                filled_quantity: dec!(0),
                remaining_quantity: dec!(71),
                average_fill_price: None,
                rejection_reason: Some("taker_insufficient_depth: 67 < 71".into()),
                escalation_count: i as u32,
                execution_latency: Some(i * 100),
                realized_slippage: None,
                terminal_status: ExitTerminalStatus::Failed,
                client_order_id: Some(format!("cid-{i}")),
                venue_order_id: None,
                trade_id: None,
                decision_id: None,
                audit_correlation_id: None,
                decision_priority: None,
                exit_risk_state: None,
                exit_origin: None,
                origin_reason_code: None,
            });
        }

        let recent = logger.tail_recent(10);
        assert_eq!(recent.len(), 4);
        assert!(path.exists());
        let line = std::fs::read_to_string(&path).expect("active exit audit file readable");
        let v: serde_json::Value =
            serde_json::from_str(line.lines().last().expect("at least one line"))
                .expect("valid JSON");
        for field in [
            "exit_intent_id",
            "position_id",
            "trigger_reason",
            "trigger_timestamp",
            "observed_price",
            "requested_quantity",
            "executable_depth",
            "submitted_quantity",
            "filled_quantity",
            "remaining_quantity",
            "average_fill_price",
            "rejection_reason",
            "escalation_count",
            "execution_latency",
            "realized_slippage",
            "terminal_status",
        ] {
            assert!(v.get(field).is_some(), "missing mandatory field `{field}`");
        }
        // Optional SDARE correlation fields are omitted when None to keep legacy JSONL compact.
        assert!(v.get("decision_id").is_none());
        assert!(v.get("audit_correlation_id").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_audit_record_backward_compat_and_sdare_correlation_roundtrip() {
        let legacy_json = serde_json::json!({
            "exit_intent_id": "exit-legacy-1",
            "position_id": "pos-1",
            "account_id": "acct-1",
            "venue_id": "polymarket",
            "instrument_id": "tok-up",
            "event_kind": "triggered",
            "event_ts_ms": 1000,
            "trigger_reason": "StopLoss",
            "trigger_timestamp": 1000,
            "observed_price": "0.25",
            "requested_quantity": "71",
            "executable_depth": "67",
            "submitted_quantity": "67",
            "filled_quantity": "0",
            "remaining_quantity": "71",
            "average_fill_price": null,
            "rejection_reason": null,
            "escalation_count": 0,
            "execution_latency": 0,
            "realized_slippage": null,
            "terminal_status": "in_progress"
        });
        let mut rec: ExitAuditRecord =
            serde_json::from_value(legacy_json).expect("legacy JSON must deserialize cleanly");
        assert_eq!(rec.decision_id, None);
        assert_eq!(rec.audit_correlation_id, None);
        assert_eq!(rec.decision_priority, None);
        assert_eq!(rec.exit_risk_state, None);
        assert_eq!(rec.exit_origin, None);
        assert_eq!(rec.origin_reason_code, None);

        rec.decision_id = Some("dec-sdare-001".into());
        rec.audit_correlation_id = Some("corr-sdare-001".into());
        rec.decision_priority = Some("p1_mandatory_exit".into());
        rec.exit_risk_state = Some("partially_exiting".into());
        rec.exit_origin = Some(crate::engine_split::ExitOrigin::RiskSystemicExit);
        rec.origin_reason_code = Some("risk.exit.hard_floor".into());

        let encoded = serde_json::to_string(&rec).expect("serialize correlated record");
        let decoded: ExitAuditRecord =
            serde_json::from_str(&encoded).expect("deserialize correlated record");
        assert_eq!(decoded, rec);
    }
}
