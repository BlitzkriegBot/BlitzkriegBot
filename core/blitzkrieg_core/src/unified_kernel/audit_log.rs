//! Structured background execution audit logger for `UnifiedExecutionKernel`.
//!
//! Writes one JSONL record per execution lifecycle event via `crate::store::audit_journal::append_record`
//! (atomic `O_APPEND`, torn-tail safe, non-fatal) AND emits structured `tracing`
//! events under `target: "unified_exec"` so both stdout/journald logs and
//! durable disk logs capture full diagnostic evidence for every order, fill,
//! reconciliation, and capability change.

use blitzkrieg_market_api::types::Side;
use blitzkrieg_market_api::unified_execution::capabilities::{
    CapabilityChangeEvent, CapabilitySource,
};
use blitzkrieg_market_api::unified_execution::rules::UnifiedOrderType;
use blitzkrieg_market_api::unified_execution::state_machine::UnifiedOrderState;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default disk location for unified execution audit logs.
pub const DEFAULT_AUDIT_LOG_PATH: &str = "data/audit/unified-execution.jsonl";

/// Physical execution transport tag (Dry local simulator vs Live external venue).
/// Trading rules are 100% identical across both transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTransport {
    DrySimulator,
    LiveVenue,
}

/// Single structured execution audit record persisted as one JSONL line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionAuditRecord {
    pub seq: u64,
    pub ts_ms: i64,
    pub venue_id: String,
    pub account_id: String,
    pub stage: ExecutionTransport,
    pub event: ExecutionAuditEvent,
}

/// Structured lifecycle events emitted by the unified execution path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionAuditEvent {
    IntentSubmitted {
        client_order_id: String,
        instrument_id: String,
        side: Side,
        order_type: UnifiedOrderType,
        price: Decimal,
        requested_qty: Decimal,
        normalized_qty: Decimal,
        rule_version: String,
    },
    IntentRejected {
        client_order_id: String,
        instrument_id: String,
        side: Side,
        price: Decimal,
        requested_qty: Decimal,
        reason: String,
    },
    CancelRequested {
        client_order_id: String,
        venue_order_id: Option<String>,
        reason: String,
    },
    CancelFailed {
        client_order_id: String,
        reason: String,
    },
    ReportApplied {
        report_seq: u64,
        client_order_id: String,
        report_kind: String,
        new_state: Option<UnifiedOrderState>,
        fill_qty: Option<Decimal>,
        fill_price: Option<Decimal>,
        fee_usd: Option<Decimal>,
        duplicate_ignored: bool,
        anomalies: Vec<String>,
    },
    ReconcileCompleted {
        core_available_usd: Decimal,
        core_reserved_usd: Decimal,
        venue_available_usd: Decimal,
        venue_locked_usd: Decimal,
        delta_usd: Decimal,
        diverged: bool,
        unknown_venue_orders: usize,
        reconciled_orders: usize,
    },

    WalRecoveryCompleted {
        safely_released: usize,
        held_for_reconcile: usize,
        recovered_reports: usize,
    },
    CapabilityChanged {
        instrument_id: Option<String>,
        previous_version: Option<String>,
        new_version: String,
        source: CapabilitySource,
        reason: String,
    },
}

/// Background structured logger for unified execution.
///
/// Always emits structured `tracing` logs (`target: "unified_exec"`). When
/// `jsonl_path` is `Some`, also appends durable JSONL lines via
/// `crate::store::audit_journal::append_record` (non-blocking, non-fatal on I/O failure).
#[derive(Debug)]
pub struct ExecutionAuditLogger {
    jsonl_path: Option<PathBuf>,
    seq: AtomicU64,
}

impl Default for ExecutionAuditLogger {
    fn default() -> Self {
        Self::tracing_only()
    }
}

impl ExecutionAuditLogger {
    /// Emit structured `tracing` logs only (default for unit tests and backtests).
    pub fn tracing_only() -> Self {
        Self {
            jsonl_path: None,
            seq: AtomicU64::new(0),
        }
    }

    /// Emit both structured `tracing` logs and durable JSONL lines to `path`.
    pub fn with_jsonl_path(path: impl Into<PathBuf>) -> Self {
        Self {
            jsonl_path: Some(path.into()),
            seq: AtomicU64::new(0),
        }
    }

    pub fn jsonl_path(&self) -> Option<&Path> {
        self.jsonl_path.as_deref()
    }

    /// Record one structured lifecycle event.
    pub fn record(
        &self,
        ts_ms: i64,
        venue_id: &str,
        account_id: &str,
        stage: ExecutionTransport,
        event: ExecutionAuditEvent,
    ) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        match &event {
            ExecutionAuditEvent::IntentRejected {
                client_order_id,
                instrument_id,
                reason,
                ..
            } => {
                tracing::warn!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?stage,
                    cid = client_order_id,
                    instrument = instrument_id,
                    reason,
                    "unified order intent rejected"
                );
            }
            ExecutionAuditEvent::CancelFailed {
                client_order_id,
                reason,
            } => {
                tracing::warn!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?stage,
                    cid = client_order_id,
                    reason,
                    "unified cancel request failed"
                );
            }
            ExecutionAuditEvent::ReconcileCompleted {
                delta_usd,
                diverged,
                unknown_venue_orders,
                ..
            } if *diverged || *unknown_venue_orders > 0 => {
                tracing::warn!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?stage,
                    %delta_usd,
                    diverged,
                    unknown_venue_orders,
                    "unified venue reconciliation detected divergence or unknown orders"
                );
            }
            ExecutionAuditEvent::ReportApplied {
                client_order_id,
                report_kind,
                anomalies,
                ..
            } if !anomalies.is_empty() => {
                tracing::warn!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?stage,
                    cid = client_order_id,
                    report_kind,
                    ?anomalies,
                    "unified execution report carried venue anomalies"
                );
            }
            _ => {
                tracing::info!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?stage,
                    ?event,
                    "unified execution lifecycle event"
                );
            }
        }

        if let Some(path) = &self.jsonl_path {
            let rec = ExecutionAuditRecord {
                seq,
                ts_ms,
                venue_id: venue_id.to_string(),
                account_id: account_id.to_string(),
                stage,
                event,
            };
            let _ = crate::store::audit_journal::append_record(path, &rec);
        }
    }

    /// Record a `CapabilityChangeEvent` into the `unified_exec` audit trail.
    pub fn record_capability_change(
        &self,
        change: &CapabilityChangeEvent,
        stage: ExecutionTransport,
    ) {
        let account_id = change.account_id.as_deref().unwrap_or("*");
        self.record(
            change.changed_at_ms,
            &change.venue_id,
            account_id,
            stage,
            ExecutionAuditEvent::CapabilityChanged {
                instrument_id: change.instrument_id.clone(),
                previous_version: change.previous_version.as_ref().map(|v| v.to_string()),
                new_version: change.new_version.to_string(),
                source: change.source,
                reason: change.reason.clone(),
            },
        );
    }

    /// Read the newest `limit` audit records in chronological order without
    /// loading the entire file into memory.
    pub fn tail_recent(&self, limit: usize) -> Vec<ExecutionAuditRecord> {
        let Some(path) = &self.jsonl_path else {
            return Vec::new();
        };
        let (rows, _, _) = crate::jsonl::tail_filtered::<ExecutionAuditRecord>(
            path,
            "unified_exec audit log skipped malformed lines",
            limit,
            |_| true,
        );
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::unified_execution::ids::CapabilityVersionId;

    #[test]
    fn capability_change_event_is_persisted_in_unified_exec_audit_log() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "bk-cap-change-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let audit_path = tmp_dir.join("unified-execution.cap.jsonl");
        let logger = ExecutionAuditLogger::with_jsonl_path(&audit_path);

        let change = CapabilityChangeEvent {
            venue_id: "polymarket".to_string(),
            account_id: Some("acct-1".to_string()),
            instrument_id: Some("btc-up".to_string()),
            previous_version: Some(CapabilityVersionId::new("polymarket:caps:v1")),
            new_version: CapabilityVersionId::new("polymarket:caps:v2"),
            changed_at_ms: 9_999,
            source: CapabilitySource::DynamicEvent,
            reason: "post_only temporarily unavailable during maintenance".to_string(),
        };
        logger.record_capability_change(&change, ExecutionTransport::LiveVenue);

        let rows = logger.tail_recent(10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].stage, ExecutionTransport::LiveVenue);
        assert!(matches!(
            &rows[0].event,
            ExecutionAuditEvent::CapabilityChanged {
                previous_version: Some(prev),
                new_version,
                source: CapabilitySource::DynamicEvent,
                ..
            } if prev == "polymarket:caps:v1" && new_version == "polymarket:caps:v2"
        ));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
