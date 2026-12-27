//! Structured background execution audit logger for `UnifiedExecutionKernel`
//! and `LiveGrayscaleController`.
//!
//! Writes one JSONL record per execution lifecycle event via `crate::store::audit_journal::append_record`
//! (atomic `O_APPEND`, torn-tail safe, non-fatal) AND emits structured `tracing`
//! events under `target: "unified_exec"` so both live stdout/journald logs and
//! durable disk logs capture full diagnostic evidence for every order, fill,
//! reconciliation, and circuit-breaker rollback.

use crate::unified_kernel::live_grayscale::{GrayscaleStage, RollbackReason};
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

/// Default disk location for unified execution audit logs when enabled in live runs.
pub const DEFAULT_AUDIT_LOG_PATH: &str = "data/audit/unified-execution.jsonl";

/// Single structured execution audit record persisted as one JSONL line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionAuditRecord {
    pub seq: u64,
    pub ts_ms: i64,
    pub venue_id: String,
    pub account_id: String,
    pub stage: GrayscaleStage,
    pub event: ExecutionAuditEvent,
}

/// Structured lifecycle events emitted by the unified live execution path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionAuditEvent {
    StageChanged {
        from: GrayscaleStage,
        to: GrayscaleStage,
        operator_ref: String,
        replay_verified: bool,
    },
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
    AutoRollbackTriggered {
        from_stage: GrayscaleStage,
        reason: RollbackReason,
        core_available_usd: Option<Decimal>,
        core_reserved_usd: Option<Decimal>,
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
        stage: GrayscaleStage,
        event: ExecutionAuditEvent,
    ) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        match &event {
            ExecutionAuditEvent::AutoRollbackTriggered {
                from_stage, reason, ..
            } => {
                tracing::error!(
                    target: "unified_exec",
                    seq,
                    ts_ms,
                    venue = venue_id,
                    account = account_id,
                    ?from_stage,
                    ?reason,
                    "unified live auto-rollback triggered"
                );
            }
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
    pub fn record_capability_change(&self, change: &CapabilityChangeEvent, stage: GrayscaleStage) {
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
    use crate::sim_exchange::{SimBookLevel, SimExchangeConfig, SimulatedExchange};
    use crate::unified_kernel::live_grayscale::{
        CanaryPolicy, GrayscaleError, LiveGrayscaleController,
    };
    use crate::unified_kernel::shadow_verifier::{DualTrackShadowVerifier, ShadowStep};
    use crate::unified_kernel::{UnifiedExecutionKernel, UnifiedOrderIntent, UnifiedRiskLimits};
    use blitzkrieg_market_api::unified_execution::ids::{ClientOrderId, RuleVersionId};
    use blitzkrieg_market_api::unified_execution::rules::{
        FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSemantic,
        OrderSubmissionRules,
    };
    use rust_decimal_macros::dec;
    use std::sync::Arc;

    fn polysim_rules() -> InstrumentTradingRules {
        InstrumentTradingRules {
            venue_id: "sim_exchange".to_string(),
            instrument_id: "btc-up".to_string(),
            rule_version: RuleVersionId::new("polysimulator:clob:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: dec!(1),
                max_order_size: Some(dec!(1000)),
                quantity_step: dec!(1),
                price_tick: dec!(0.01),
                min_notional: Some(dec!(1)),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
                    UnifiedOrderType::FillAndKill,
                ],
                reduce_only_allows_below_min_size: false,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: None,
                fill_quantity_step: None,
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: dec!(0),
                taker_fee_bps: dec!(175),
                fee_curve_id: Some("binary_variance_curve".to_string()),
            },
        }
    }

    #[tokio::test]
    async fn direct_full_live_cutover_requires_replay_equivalence_and_writes_jsonl_audit_log() {
        let mut verifier = DualTrackShadowVerifier::new(
            "replay-acct",
            dec!(1000),
            vec![polysim_rules()],
            SimExchangeConfig::default(),
            UnifiedRiskLimits::default(),
        );
        let replay_steps = vec![
            ShadowStep::BookUpdate {
                instrument_id: "btc-up".to_string(),
                bids: vec![SimBookLevel {
                    price: dec!(0.49),
                    size: dec!(25),
                }],
                asks: vec![SimBookLevel {
                    price: dec!(0.50),
                    size: dec!(15.8),
                }],
                ts_ms: 1_000,
            },
            ShadowStep::Submit(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new("r-buy-1"),
                account_id: "replay-acct".to_string(),
                instrument_id: "btc-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec!(0.50),
                quantity: dec!(10),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_010,
            }),
            ShadowStep::Submit(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new("r-rest-2"),
                account_id: "replay-acct".to_string(),
                instrument_id: "btc-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitPostOnly,
                price: dec!(0.48),
                quantity: dec!(5),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_020,
            }),
            ShadowStep::Cancel {
                account_id: "replay-acct".to_string(),
                client_order_id: ClientOrderId::new("r-rest-2"),
                reason: "replay_cancel".to_string(),
                ts_ms: 1_030,
            },
        ];
        let proof = verifier.run(&replay_steps).await;
        assert!(proof.is_equivalent(), "replay proof must pass: {proof:?}");

        let tmp_dir = std::env::temp_dir().join(format!(
            "bk-unified-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let audit_path = tmp_dir.join("unified-execution.jsonl");
        let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
        sim.register_rules(polysim_rules());
        sim.seed_account_cash("live-acct", dec!(1000));
        let _ = sim.apply_book_snapshot(
            "btc-up",
            vec![SimBookLevel {
                price: dec!(0.49),
                size: dec!(20),
            }],
            vec![SimBookLevel {
                price: dec!(0.50),
                size: dec!(20),
            }],
            2_000,
        );
        let mut kernel = UnifiedExecutionKernel::new(sim.clone(), UnifiedRiskLimits::default());
        kernel.seed_account_cash("live-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, CanaryPolicy::default())
            .with_audit_log_path(&audit_path);

        let mut bad_proof = proof.clone();
        bad_proof.cash_drift_usd = dec!(0.05);
        assert!(matches!(
            ctrl.enable_direct_full_live("op-path-b", &bad_proof, &["live-acct"], 2_000),
            Err(GrayscaleError::StagePromotionBlocked(_))
        ));
        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);

        ctrl.enable_direct_full_live("op-path-b", &proof, &["live-acct"], 2_010)
            .unwrap();
        assert_eq!(ctrl.stage(), GrayscaleStage::FullLive);

        ctrl.submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("live-b-1"),
            account_id: "live-acct".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 2_015,
        })
        .await
        .unwrap();
        ctrl.poll_and_apply_reports("live-acct", 2_020)
            .await
            .unwrap();
        let _ = ctrl.reconcile_account("live-acct", 2_030).await.unwrap();
        ctrl.trigger_emergency_rollback("op-path-b", "drill_check", 2_040);
        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);

        let records = ctrl.audit_logger().tail_recent(50);
        assert!(
            records.iter().any(|r| matches!(
                &r.event,
                ExecutionAuditEvent::StageChanged {
                    to: GrayscaleStage::FullLive,
                    replay_verified: true,
                    ..
                }
            )),
            "expected replay-verified FullLive stage record"
        );
        assert!(
            records.iter().any(|r| matches!(
                &r.event,
                ExecutionAuditEvent::IntentSubmitted {
                    client_order_id,
                    normalized_qty,
                    ..
                } if client_order_id == "live-b-1" && *normalized_qty == dec!(10)
            )),
            "expected IntentSubmitted audit record"
        );
        assert!(
            records
                .iter()
                .any(|r| matches!(&r.event, ExecutionAuditEvent::ReportApplied { .. })),
            "expected ReportApplied audit record"
        );
        assert!(
            records.iter().any(|r| matches!(
                &r.event,
                ExecutionAuditEvent::ReconcileCompleted {
                    diverged: false,
                    ..
                }
            )),
            "expected ReconcileCompleted audit record"
        );
        assert!(
            records
                .iter()
                .any(|r| matches!(&r.event, ExecutionAuditEvent::AutoRollbackTriggered { .. })),
            "expected AutoRollbackTriggered audit record"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn core_service_emits_unified_audit_jsonl_for_submit_fill_cancel_and_reconcile() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "bk-core-unified-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let audit_path = tmp_dir.join("unified-execution.dry.jsonl");
        let cfg = crate::service::CoreConfig {
            mode: crate::model::Mode::Dry,
            dry_seed_balance: dec!(1000),
            unified_audit_log_path: Some(audit_path.to_string_lossy().into_owned()),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            execution_policy_path: None,
            ..Default::default()
        };
        let mut core = crate::service::Core::with_account_book(
            cfg,
            crate::account::AccountLedgers::single_default(1_000),
        );
        core.book_snapshot(
            "tok-audit-1",
            vec![(dec!(0.49), dec!(50))],
            vec![(dec!(0.50), dec!(50))],
            1_000,
        );

        let taker_req = crate::model::OrderRequest {
            token_id: "tok-audit-1".to_string(),
            condition_id: "cond-audit-1".to_string(),
            side: Side::Buy,
            mode: crate::model::FillPolicy::Taker,
            price: dec!(0.50),
            size: dec!(10),
            internal_key: "audit-taker-1".to_string(),
            strategy: "test_strat".to_string(),
            asset: "BTC".to_string(),
            direction: "up".to_string(),
            round_slot: 0,
            account_id: crate::model::default_account_id(),
        };
        let _ = core.place(taker_req, 0, 1_010).unwrap();

        core.book_snapshot(
            "tok-audit-2",
            vec![(dec!(0.49), dec!(50))],
            vec![(dec!(0.50), dec!(50))],
            1_015,
        );
        let maker_req = crate::model::OrderRequest {
            token_id: "tok-audit-2".to_string(),
            condition_id: "cond-audit-2".to_string(),
            side: Side::Buy,
            mode: crate::model::FillPolicy::Maker,
            price: dec!(0.40),
            size: dec!(10),
            internal_key: "audit-maker-1".to_string(),
            strategy: "test_strat".to_string(),
            asset: "ETH".to_string(),
            direction: "up".to_string(),
            round_slot: 0,
            account_id: crate::model::default_account_id(),
        };
        let maker_outcome = core.place(maker_req, 0, 1_020).unwrap();
        core.cancel(&maker_outcome.0, 1_030).unwrap();

        let snap = crate::reconcile::VenueSnapshot {
            open_order_ids: Vec::new(),
            trades: Vec::new(),
            now_ms: 1_040,
        };
        let _ = core.reconcile(snap).unwrap();

        let records = core.unified_audit_logger().tail_recent(50);
        assert!(
            records
                .iter()
                .any(|r| matches!(r.event, ExecutionAuditEvent::IntentSubmitted { .. })),
            "expected IntentSubmitted in core audit log"
        );
        assert!(
            records
                .iter()
                .any(|r| matches!(r.event, ExecutionAuditEvent::ReportApplied { .. })),
            "expected ReportApplied in core audit log"
        );
        assert!(
            records
                .iter()
                .any(|r| matches!(r.event, ExecutionAuditEvent::CancelRequested { .. })),
            "expected CancelRequested in core audit log"
        );
        assert!(
            records
                .iter()
                .any(|r| matches!(r.event, ExecutionAuditEvent::ReconcileCompleted { .. })),
            "expected ReconcileCompleted in core audit log"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn capability_change_event_is_persisted_in_unified_exec_audit_log() {
        use blitzkrieg_market_api::unified_execution::ids::CapabilityVersionId;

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
        logger.record_capability_change(&change, GrayscaleStage::FullLive);

        let rows = logger.tail_recent(10);
        assert_eq!(rows.len(), 1);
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
